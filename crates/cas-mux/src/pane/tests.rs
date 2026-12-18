#[cfg(test)]
mod cases {
    use crate::harness::SupervisorCli;
    use crate::pane::{Pane, PaneKind};

    #[cfg(unix)]
    #[tokio::test]
    async fn pane_handoff_keeps_scrollback_draft_and_live_pty() {
        let pty = crate::Pty::spawn("handoff-pane", crate::PtyConfig {
            command: "sh".into(),
            args: vec!["-c".into(), "read line; printf 'after:%s\\n' \"$line\"; read end".into()],
            rows: 4, cols: 30, ..Default::default()
        }).unwrap();
        let mut pane = Pane::with_pty("handoff-pane", PaneKind::Worker, pty, 4, 30, SupervisorCli::Codex).unwrap();
        for row in 0..12 { pane.feed(format!("line-{row}\r\n").as_bytes()).unwrap(); }
        pane.feed(b"\x1b[31mred\x1b[0m").unwrap();
        pane.deliver_user_input(b"draft", crate::UserInputKind::KeyStream).await.unwrap();
        pane.deliver_user_input(b"\x1b[200~ab", crate::UserInputKind::KeyStream).await.unwrap();
        let pid = pane.process_group_id();
        let handoff = pane.prepare_handoff().await.unwrap();
        let rows_before: Vec<_> = (0..pane.scrollback_info().total_scrollback)
            .map(|row| pane.terminal.dump_screen_row(row).unwrap()).collect();
        let mut restored = Pane::from_handoff(&handoff).unwrap();
        assert_eq!(restored.process_group_id(), pid);
        assert_eq!(restored.pty_winsize(), Some((4, 30)));
        assert!(restored.is_composer_dirty(), "a live operator draft must keep its hold");
        assert_eq!((0..restored.scrollback_info().total_scrollback)
            .map(|row| restored.terminal.dump_screen_row(row).unwrap()).collect::<Vec<_>>(), rows_before);
        restored.resume_after_handoff().unwrap();
        // cas-1837: the paste the old daemon saw open still ends with its text in the draft.
        restored.deliver_user_input(b"\x1b[201~", crate::UserInputKind::KeyStream).await.unwrap();
        assert!(restored.is_composer_dirty(), "pasted text stays protected across the handoff");
        restored.deliver_user_input(b"-continued\r", crate::UserInputKind::KeyStream).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                restored.drain_output();
                if restored.dump_viewport().unwrap().contains("after:draft") { break; }
                tokio::task::yield_now().await;
            }
        }).await.expect("input must still reach the same child after handoff");
        restored.kill_tree_force();
    }

    #[test]
    fn test_pane_kind_as_str() {
        assert_eq!(PaneKind::Worker.as_str(), "worker");
        assert_eq!(PaneKind::Supervisor.as_str(), "supervisor");
        assert_eq!(PaneKind::Director.as_str(), "director");
    }

    #[test]
    fn test_director_pane() {
        let pane = Pane::director("test-director", 24, 80).expect("create pane");
        assert_eq!(pane.id(), "test-director");
        assert_eq!(pane.kind(), &PaneKind::Director);
        assert_eq!(pane.title(), "Director");
        assert!(!pane.has_exited());
        assert_eq!(pane.input_byte_counts(), (0, 0));
    }

    #[test]
    fn test_pane_feed_and_dump() {
        let mut pane = Pane::director("test", 24, 80).expect("create pane");
        pane.feed(b"Hello, World!").expect("feed");
        let content = pane.dump_viewport().expect("dump viewport");
        assert!(content.contains("Hello, World!"));
    }

    #[test]
    fn test_pane_ansi_colors() {
        let mut pane = Pane::director("test", 24, 80).expect("create pane");
        pane.feed(b"\x1b[31mRed\x1b[0m Normal").expect("feed");
        let content = pane.dump_viewport().expect("dump viewport");
        assert!(content.contains("Red"));
        assert!(content.contains("Normal"));
    }

    #[test]
    fn test_pane_scroll() {
        let mut pane = Pane::director("test", 5, 80).expect("create pane");

        for i in 0..20 {
            pane.feed(format!("Line {i}\r\n").as_bytes())
                .expect("feed line");
        }

        let live: Vec<_> = (0..pane.rows()).map(|row| pane.dump_row(row).unwrap()).collect();
        pane.scroll(-5).unwrap();
        let offset = pane.scroll_offset();
        assert!(offset > 0);
        assert_ne!(pane.dump_row(0).unwrap(), live[0]);
        assert_eq!((0..pane.rows()).map(|row| pane.dump_live_row(row).unwrap()).collect::<Vec<_>>(), live);
        assert_eq!(pane.scroll_offset(), offset);
        assert!(pane.scroll(3).is_ok());
        assert!(pane.scroll_to_top().is_ok());
        assert!(pane.scroll_to_bottom().is_ok());
        pane.feed(b"\x1b[?1049hAlternate screen").unwrap();
        assert_eq!(pane.dump_live_row(0).unwrap(), pane.dump_row(0).unwrap());
    }

    #[test]
    fn test_scrollback_info() {
        let pane = Pane::director("test", 24, 80).expect("create pane");
        let info = pane.scrollback_info();

        assert_eq!(info.viewport_offset, 0);
        assert_eq!(info.viewport_rows, 24);
        assert!(info.total_scrollback >= info.viewport_rows as u32);
    }

    #[test]
    fn test_get_full_snapshot() {
        let mut pane = Pane::director("test", 5, 10).expect("create pane");
        for i in 0..5 {
            pane.feed(format!("Line {i}\r\n").as_bytes())
                .expect("feed line");
        }

        let snapshot = pane.get_full_snapshot().expect("snapshot");
        assert_eq!(snapshot.rows, 5);
        assert_eq!(snapshot.cols, 10);
        assert_eq!(snapshot.cells.len(), 50);
    }

    #[test]
    fn test_create_snapshot_no_cache() {
        let mut pane = Pane::director("test", 5, 10).expect("create pane");
        for i in 0..5 {
            pane.feed(format!("Row {i}\r\n").as_bytes())
                .expect("feed row");
        }

        let (snapshot, cache_rows, cache_start) = pane
            .create_snapshot_with_cache(0)
            .expect("snapshot with cache");
        assert_eq!(snapshot.rows, 5);
        assert!(cache_rows.is_empty());
        assert!(cache_start.is_none());
    }

    #[test]
    fn test_create_snapshot_with_cache() {
        let mut pane = Pane::director("test", 5, 80).expect("create pane");

        for i in 0..30 {
            pane.feed(format!("Line {i}\r\n").as_bytes())
                .expect("feed line");
        }

        pane.scroll(-10).expect("scroll up");

        let (snapshot, cache_rows, cache_start) = pane
            .create_snapshot_with_cache(20)
            .expect("snapshot with cache");
        assert_eq!(snapshot.rows, 5);
        assert!(cache_start.is_some());

        for row in &cache_rows {
            assert!(row.screen_row < pane.scrollback_lines());
        }
    }

    #[test]
    fn scrollback_page_is_absolute_and_bounded_without_moving_viewport() {
        let mut pane = Pane::director("test", 5, 80).expect("create pane");
        for i in 0..40 {
            pane.feed(format!("Line {i}\r\n").as_bytes())
                .expect("feed line");
        }
        let offset_before = pane.scroll_offset();

        let rows = pane.scrollback_page(3, 7);

        assert_eq!(rows.len(), 7);
        assert_eq!(rows.first().map(|row| row.screen_row), Some(3));
        assert_eq!(rows.last().map(|row| row.screen_row), Some(9));
        assert_eq!(pane.scroll_offset(), offset_before);
    }

    #[test]
    fn test_strip_literal_cursor_report_echo() {
        let input = b"hello ^[[12;34R world";
        let cleaned = Pane::strip_literal_cursor_reports(input);
        assert_eq!(cleaned.as_ref(), b"hello  world");
    }

    #[test]
    fn test_strip_literal_cursor_report_noop_for_normal_text() {
        let input = b"normal output with [brackets] and numbers 12;34R";
        let cleaned = Pane::strip_literal_cursor_reports(input);
        assert_eq!(cleaned.as_ref(), input);
    }

    // =========================================================================
    // update_alt_screen unit tests — verify the fixed outer-loop guard
    // (was `while i + 4 < data.len()`, now `while i < data.len()` with inner
    //  bounds checks). These test sequences short enough that the old guard
    //  would silently skip them.
    // =========================================================================

    #[test]
    fn update_alt_screen_handles_minimum_length_seq() {
        // Shortest valid sequence: ESC [ ? 4 7 h = 6 bytes (mode 47).
        // With the old guard (i + 4 < len) this was only reached when i == 0
        // AND len > 4, but if the data was exactly 6 bytes the loop ran while
        // 0 + 4 < 6, i.e. for i in 0..1. That still works — but let's confirm.
        let data = b"\x1b[?47h";
        assert!(Pane::update_alt_screen(data, false));
    }

    #[test]
    fn update_alt_screen_detects_1049_entry() {
        let data = b"\x1b[?1049h";
        assert!(Pane::update_alt_screen(data, false));
    }

    #[test]
    fn update_alt_screen_last_sequence_wins() {
        // Enter then exit in the same slice — last (exit) must win.
        let data = b"\x1b[?1049h\x1b[?1049l";
        assert!(!Pane::update_alt_screen(data, false));
    }

    #[test]
    fn update_alt_screen_preserves_current_on_empty_input() {
        assert!(Pane::update_alt_screen(b"", true));
        assert!(!Pane::update_alt_screen(b"", false));
    }

    // ---- memchr fast-path regression coverage (cas-219d) --------------------
    //
    // The scanner has a SIMD `memchr` fast-path that skips bulk non-ESC bytes.
    // These tests pin down the behavioural invariants that the optimisation
    // must preserve: large ESC-free inputs return the current state unchanged
    // (and don't burn CPU), and ESC bytes embedded in bulk text are still
    // matched against the DEC pattern correctly.

    #[test]
    fn update_alt_screen_esc_free_64k_preserves_state() {
        // 64 KiB of ASCII with no 0x1b byte — must return the current state
        // verbatim, regardless of polarity.
        let mut data = Vec::with_capacity(64 * 1024);
        let line = b"the quick brown fox jumps over the lazy dog 0123456789\n";
        while data.len() < 64 * 1024 {
            data.extend_from_slice(line);
        }
        data.truncate(64 * 1024);
        assert!(!data.contains(&0x1b));

        assert!(!Pane::update_alt_screen(&data, false));
        assert!(Pane::update_alt_screen(&data, true));
    }

    #[test]
    fn update_alt_screen_finds_match_after_long_run_of_ascii() {
        // A real DEC 1049 h sequence buried at the end of a 64 KiB ASCII blob.
        // This is the regression scenario for the memchr fast-path: it must
        // still find and act on the embedded sequence rather than bailing
        // because there was no ESC near the start.
        let mut data = vec![b'.'; 64 * 1024];
        data.extend_from_slice(b"\x1b[?1049h");
        assert!(Pane::update_alt_screen(&data, false));

        // Same shape, exiting: a 1049 l after a long run must flip state back.
        let mut data = vec![b'.'; 64 * 1024];
        data.extend_from_slice(b"\x1b[?1049l");
        assert!(!Pane::update_alt_screen(&data, true));
    }

    // ---- cas-e0b9: CSI sub-parameter handling --------------------------------
    //
    // ECMA-48 §5.4.2 allows sub-parameters after a parameter via `;` (param
    // separator) or `:` (sub-parameter separator). xterm emitters routinely
    // produce e.g. `\x1b[?1049;1h`. The scanner consumes any run of
    // `[0-9;:]` after the first parameter and then evaluates `h`/`l` against
    // the leading mode number — so the sub-parameter does not block
    // alt-screen detection.

    #[test]
    fn update_alt_screen_handles_sub_param_with_semicolon_cas_e0b9() {
        assert!(Pane::update_alt_screen(b"\x1b[?1049;1h", false));
        assert!(!Pane::update_alt_screen(b"\x1b[?1049;1l", true));
    }

    #[test]
    fn update_alt_screen_handles_sub_param_with_colon_cas_e0b9() {
        assert!(Pane::update_alt_screen(b"\x1b[?1049:1h", false));
        assert!(!Pane::update_alt_screen(b"\x1b[?1049:1l", true));
    }

    #[test]
    fn update_alt_screen_handles_multi_param_chain_cas_e0b9() {
        // Chain of additional parameters/sub-params — leading mode still wins.
        assert!(Pane::update_alt_screen(b"\x1b[?1049;1;2:3h", false));
        assert!(Pane::update_alt_screen(b"\x1b[?47;0h", false));
    }

    #[test]
    fn update_alt_screen_sub_param_truncated_no_terminator() {
        // Truncated mid-sub-param: scanner must not flip state, must not panic.
        assert!(!Pane::update_alt_screen(b"\x1b[?1049;", false));
        assert!(!Pane::update_alt_screen(b"\x1b[?1049;1", false));
    }

    #[test]
    fn update_alt_screen_unknown_mode_with_sub_param_ignored() {
        // A non-alt-screen mode (e.g. 25 = cursor visibility) with sub-params
        // must not accidentally flip alt-screen state.
        assert!(!Pane::update_alt_screen(b"\x1b[?25;1h", false));
        assert!(Pane::update_alt_screen(b"\x1b[?25;1h", true));
    }

    /// cas-4cd6: Claude Code's fullscreen TUI emits these exact bytes (captured
    /// from a live 2.1.287 PTY). The pane must report SGR click interest only
    /// once both a press-reporting mode and SGR encoding are on.
    #[test]
    fn mouse_modes_track_claude_fullscreen_sequence_cas_4cd6() {
        let mut pane = Pane::director("test", 24, 80).expect("create pane");
        assert!(!pane.wants_sgr_mouse_clicks());
        pane.feed(b"\x1b[?1049h\x1b[?1000h").unwrap();
        assert!(
            !pane.wants_sgr_mouse_clicks(),
            "press reporting without SGR encoding must not take SGR clicks"
        );
        pane.feed(b"\x1b[?1002h\x1b[?1003h\x1b[?1006h").unwrap();
        assert!(pane.wants_sgr_mouse_clicks());
        assert!(pane.is_in_alt_screen(), "alt-screen tracking unchanged");

        // Turning every press mode off revokes interest even with SGR still on.
        pane.feed(b"\x1b[?1003l\x1b[?1002l\x1b[?1000l").unwrap();
        assert!(!pane.wants_sgr_mouse_clicks());
    }

    #[test]
    fn mouse_modes_multi_param_and_split_chunks_cas_4cd6() {
        let mut pane = Pane::director("test", 24, 80).expect("create pane");
        // One sequence carrying both parameters.
        pane.feed(b"\x1b[?1000;1006h").unwrap();
        assert!(pane.wants_sgr_mouse_clicks());
        pane.feed(b"\x1b[?1000;1006l").unwrap();
        assert!(!pane.wants_sgr_mouse_clicks());

        // A sequence split across reads is still seen whole via the carry.
        pane.feed(b"\x1b[?1000h\x1b[?10").unwrap();
        pane.feed(b"06h").unwrap();
        assert!(pane.wants_sgr_mouse_clicks());

        // Unrelated modes never touch mouse state.
        let mut other = Pane::director("other", 24, 80).expect("create pane");
        other
            .feed(b"\x1b[?25h\x1b[?2004h\x1b[?1004h\x1b[?1049h")
            .unwrap();
        assert!(!other.wants_sgr_mouse_clicks());
    }

    #[test]
    fn mouse_modes_reset_on_exit_cas_4cd6() {
        let mut pane = Pane::director("test", 24, 80).expect("create pane");
        pane.feed(b"\x1b[?1049h\x1b[?1000h\x1b[?1006h").unwrap();
        assert!(pane.wants_sgr_mouse_clicks());
        // A killed TUI never emits the `l` resets; exit must clear them.
        pane.mark_exited(Some(1));
        assert!(!pane.wants_sgr_mouse_clicks());
    }

    #[test]
    fn update_alt_screen_sparse_non_dec_esc_ignored() {
        // ESC bytes followed by non-'[' must not be treated as DEC sequences.
        // The fast-path advances past each ESC; correctness is verified by
        // the final state being the unchanged `current` value.
        let mut data = Vec::with_capacity(8 * 1024);
        let chunk = b"normal text\x1bX more text\x1bY tail";
        while data.len() < 8 * 1024 {
            data.extend_from_slice(chunk);
        }
        assert!(!Pane::update_alt_screen(&data, false));
        assert!(Pane::update_alt_screen(&data, true));
    }

    // =========================================================================
    // trailing_dec_partial unit tests — verify carry-buffer detection
    // =========================================================================

    #[test]
    fn trailing_dec_partial_bare_esc() {
        let data = b"hello\x1b";
        let partial = Pane::trailing_dec_partial(data);
        assert_eq!(partial, b"\x1b");
    }

    #[test]
    fn trailing_dec_partial_esc_bracket() {
        let data = b"abc\x1b[";
        let partial = Pane::trailing_dec_partial(data);
        assert_eq!(partial, b"\x1b[");
    }

    #[test]
    fn trailing_dec_partial_esc_bracket_question() {
        let data = b"\x1b[?";
        let partial = Pane::trailing_dec_partial(data);
        assert_eq!(partial, b"\x1b[?");
    }

    #[test]
    fn trailing_dec_partial_esc_bracket_question_digits() {
        let data = b"junk\x1b[?104";
        let partial = Pane::trailing_dec_partial(data);
        assert_eq!(partial, b"\x1b[?104");
    }

    #[test]
    fn trailing_dec_partial_complete_sequence_not_partial() {
        // A complete sequence should NOT be kept — it ends with h/l.
        let data = b"\x1b[?1049h";
        let partial = Pane::trailing_dec_partial(data);
        assert!(
            partial.is_empty(),
            "complete sequence must not be carried: {partial:?}"
        );
    }

    #[test]
    fn trailing_dec_partial_empty_input() {
        assert!(Pane::trailing_dec_partial(b"").is_empty());
    }

    #[test]
    fn trailing_dec_partial_no_esc() {
        assert!(Pane::trailing_dec_partial(b"hello world").is_empty());
    }

    /// Test that scrolling an empty pane (no scrollback) returns Ok (no-op, not an error).
    ///
    /// AC #5 (cas-3b18): `RUST_LOG=info` must produce no "Failed to scroll focused pane:"
    /// or "Failed to scroll terminal: code …" log lines during normal scroll operations.
    /// That warning fires only if `Pane::scroll` returns `Err`.  This test pins the
    /// ghostty_vt contract: scrolling a viewport with no scrollback above the visible
    /// region must be a silent no-op (return code 0), not an error.
    #[test]
    fn test_scroll_empty_pane_is_ok_not_error() {
        let mut pane = Pane::director("test-empty", 24, 80).expect("create pane");
        // No content fed — scrollback is empty (just the 24-row visible viewport).
        assert!(
            pane.scroll(-3).is_ok(),
            "scrolling empty pane up should be a silent no-op (Ok), not an error"
        );
        assert!(
            pane.scroll(3).is_ok(),
            "scrolling empty pane down should be a silent no-op (Ok), not an error"
        );
    }

    /// cas-4b99: per-byte KeyStream paste must not mark turn_in_flight; Enter after
    /// terminator must. Pane-local tracker survives split packets across delivers.
    #[test]
    fn deliver_user_input_bracketed_paste_stream_cas_4b99() {
        use crate::pane::UserInputKind;

        let pane = Pane::director("paste-stream", 10, 40).expect("create pane");
        assert!(!pane.is_turn_in_flight());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // Split start + body with CR/LF + split end — director has no PTY so write
        // fails, but submit marking runs before write.
        let chunks: &[&[u8]] = &[b"\x1b[20", b"0~line1\nline2\r", b"\x1b[201", b"~"];
        rt.block_on(async {
            for chunk in chunks {
                let _ = pane
                    .deliver_user_input(chunk, UserInputKind::KeyStream)
                    .await;
            }
        });
        assert!(
            !pane.is_turn_in_flight(),
            "embedded CR/LF inside bracketed paste must not mark submit"
        );

        rt.block_on(async {
            let _ = pane
                .deliver_user_input(b"\r", UserInputKind::KeyStream)
                .await;
        });
        assert!(
            pane.is_turn_in_flight(),
            "Enter after paste terminator must mark submit"
        );

        // StructuredPaste never marks even with embedded CR (independent of tracker).
        pane.clear_turn_in_flight();
        let paste = b"\x1b[200~x\ny\r\x1b[201~";
        rt.block_on(async {
            let _ = pane
                .deliver_user_input(paste, UserInputKind::StructuredPaste)
                .await;
        });
        assert!(!pane.is_turn_in_flight());

        // Pure predicates (fresh tracker).
        assert!(Pane::key_stream_is_submit(b"\r"));
        assert!(!Pane::key_stream_is_submit(paste));
        assert!(Pane::key_stream_is_submit(b"\x1b[200~a\nb\x1b[201~\r"));
    }

    /// cas-1afe: Claude/Codex do not expose an authoritative normal-completion
    /// event to the mux. Their tracked bit is intentionally sticky after submit
    /// and must never be consumed as a busy/idle signal.
    #[test]
    fn claude_codex_turn_flag_is_not_a_normal_completion_signal_cas_1afe() {
        for harness in [SupervisorCli::Claude, SupervisorCli::Codex] {
            let mut pane =
                Pane::director(format!("{harness:?}-turn-state"), 10, 40).expect("create pane");
            pane.set_harness(harness);

            pane.mark_turn_in_flight();
            pane.refresh_harness_turn_state();
            assert!(
                pane.is_turn_in_flight(),
                "{harness:?} refresh must not invent normal completion"
            );

            pane.mark_turn_completed();
            assert!(
                !pane.is_turn_in_flight(),
                "an explicit authoritative completion may still clear the tracker"
            );
        }
    }

    /// cas-1a4d: attached-client input leaves a pane dirty until the operator
    /// submits or explicitly clears the composer. Structured paste is draft
    /// content even though it must not mark a turn in flight.
    #[test]
    fn composer_dirty_tracks_draft_submit_and_clear_cas_1a4d() {
        use crate::pane::UserInputKind;

        let pane = Pane::director("composer-state", 10, 40).expect("create pane");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        assert!(!pane.is_composer_dirty());
        rt.block_on(async {
            let _ = pane
                .deliver_user_input(b"draft", UserInputKind::KeyStream)
                .await;
        });
        assert!(pane.is_composer_dirty(), "printable input creates a draft");

        rt.block_on(async {
            let _ = pane
                .deliver_user_input(b"\x15", UserInputKind::KeyStream)
                .await;
        });
        assert!(!pane.is_composer_dirty(), "Ctrl+U clears the composer");

        rt.block_on(async {
            let _ = pane
                .deliver_user_input(b"pasted text", UserInputKind::StructuredPaste)
                .await;
        });
        assert!(
            pane.is_composer_dirty(),
            "structured paste is unsubmitted composer content"
        );

        rt.block_on(async {
            let _ = pane
                .deliver_user_input(b"\r", UserInputKind::KeyStream)
                .await;
        });
        assert!(
            !pane.is_composer_dirty(),
            "Enter submits and clears the draft"
        );
        assert!(pane.is_turn_in_flight(), "Enter still starts a turn");

        // cas-1837: paste framing is not content. An empty paste, whole or
        // split, leaves the composer as it was; an open paste protects it.
        let send = |bytes: &[u8], kind| {
            rt.block_on(async {
                let _ = pane.deliver_user_input(bytes, kind).await;
            })
        };
        send(b"\x1b[200~\x1b[201~", UserInputKind::StructuredPaste);
        assert!(!pane.is_composer_dirty(), "an empty structured paste is no draft");
        send(b"hi", UserInputKind::KeyStream);
        send(b"\x1b[200~", UserInputKind::KeyStream);
        assert!(pane.is_composer_dirty(), "an open paste protects the composer");
        send(b"\x1b[20", UserInputKind::KeyStream);
        send(b"1~", UserInputKind::KeyStream);
        send(b"\x7f\x7f", UserInputKind::KeyStream);
        assert!(!pane.is_composer_dirty(), "a split empty paste kept the draft length");
        send(b"\x1b[200~x\x1b[201~", UserInputKind::KeyStream);
        assert!(pane.is_composer_dirty(), "pasted text is a draft");
    }

    /// cas-0b64: CSI/SS3 cursor navigation is control input, not draft text.
    /// A navigation key must also preserve an existing draft, while standalone
    /// Esc retains its explicit-clear behavior.
    #[test]
    fn composer_navigation_keys_do_not_create_a_draft_cas_0b64() {
        use crate::pane::UserInputKind;

        let mut pane = Pane::director("composer-navigation", 10, 40).expect("create pane");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            for navigation in [
                b"\x1b[A".as_slice(),
                b"\x1b[B".as_slice(),
                b"\x1b[C".as_slice(),
                b"\x1b[D".as_slice(),
                b"\x1bOA".as_slice(),
            ] {
                let _ = pane
                    .deliver_user_input(navigation, UserInputKind::KeyStream)
                    .await;
                assert!(
                    !pane.is_composer_dirty(),
                    "navigation sequence {navigation:?} must not create a draft"
                );
            }

            let _ = pane
                .deliver_user_input(b"draft", UserInputKind::KeyStream)
                .await;
            let _ = pane
                .deliver_user_input(b"\x1b[A", UserInputKind::KeyStream)
                .await;
        });
        assert!(
            pane.is_composer_dirty(),
            "navigation must not clear an existing draft"
        );
        // cas-1837: a lone keystream Esc may begin a key or reply split across chunks, so the
        // draft stays protected until the Esc has waited; then it is the Esc key.
        pane.escape_wait = std::time::Duration::from_secs(3600);
        rt.block_on(async {
            let _ = pane
                .deliver_user_input(b"\x1b", UserInputKind::KeyStream)
                .await;
        });
        assert!(pane.is_composer_dirty(), "a lone Esc keeps the draft while it waits");
        pane.escape_wait = std::time::Duration::ZERO;
        assert!(!pane.is_composer_dirty(), "standalone Esc still clears once it has waited");

        // cas-1837: agy turns on the kitty keyboard protocol and modifyOtherKeys,
        // so a terminal attached over the GUI or WebSocket sends its clear keys
        // encoded. Each one clears a draft; Shift+Up still keeps one, and an
        // encoded Ctrl+Y (yank) can insert text into an empty composer.
        let send = |bytes: &[u8]| {
            rt.block_on(async {
                let _ = pane.deliver_user_input(bytes, UserInputKind::KeyStream).await;
            })
        };
        send(b"O");
        send(b"K");
        assert!(pane.is_composer_dirty(), "OK typed after the waited Esc is a draft");
        send(b"\x7f\x7f");
        assert!(!pane.is_composer_dirty(), "of known length, not the rest of an SS3 key");
        for clear in [
            b"\x1b[27u".as_slice(),
            b"\x1b[117;5u",
            b"\x1b[99;5u",
            b"\x1b[27;5;117~",
            b"\x1b[57414u",
        ] {
            send(b"draft");
            send(b"\x1b[1;2A");
            assert!(pane.is_composer_dirty(), "Shift+Up keeps the draft");
            send(clear);
            assert!(!pane.is_composer_dirty(), "{clear:?} clears the draft");
        }
        send(b"\x1b[121;5u");
        assert!(pane.is_composer_dirty(), "an encoded yank is a draft");
        send(b"\x1b[117;5u");

        // cas-1837: Ctrl+U or Enter after an unfinished sequence still acts,
        // and the next character typed is a draft, not that sequence's end.
        for act in [b"\x15".as_slice(), b"\r"] {
            send(b"draft\x1b[1;");
            send(act);
            assert!(!pane.is_composer_dirty(), "{act:?} ends the sequence and clears");
            send(b"a");
            assert!(pane.is_composer_dirty(), "the next character is a draft");
            send(b"\x15");
        }
    }

    /// cas-062b: a draft typed and then erased with Backspace is an empty
    /// composer, so it must not hold an operator message for 107 s. Erasing
    /// only part of it, or editing after moving the cursor, is still a draft.
    #[test]
    fn composer_erased_with_backspace_is_clean_cas_062b() {
        use crate::pane::UserInputKind;

        let pane = Pane::director("composer-erased", 10, 40).expect("create pane");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let send = |bytes: &[u8]| {
            rt.block_on(async {
                let _ = pane.deliver_user_input(bytes, UserInputKind::KeyStream).await;
            })
        };

        send(b"ok sl");
        send("\u{e9}".as_bytes());
        send(b"\x7f\x7f\x7f");
        assert!(pane.is_composer_dirty(), "three of six characters remain");
        send(b"\x7f\x7f");
        send(b"\x08");
        assert!(!pane.is_composer_dirty(), "every typed character was erased");
        send(b"\x7f");
        assert!(!pane.is_composer_dirty(), "Backspace on an empty composer types nothing");

        // After a cursor move or a meta key, a Backspace may erase nothing,
        // so the length is unknown and the draft stays protected.
        for moved in [b"\x1b[D".as_slice(), b"\x01", b"\x1bb"] {
            send(b"ab");
            send(moved);
            send(b"\x7f\x7f\x7f");
            assert!(pane.is_composer_dirty(), "{moved:?} then Backspace keeps the draft");
            send(b"\x15");
        }
    }

    /// cas-71762: a terminal's reply to the harness's XTVERSION or colour
    /// query arrives on the attached client's keystream. It is a string, not
    /// typing: it must not leave an empty composer dirty (which held every
    /// supervisor wake with "inline pane has an active composer"), and it
    /// must not disturb a real draft or hide text typed after it.
    #[test]
    fn terminal_replies_are_not_composer_drafts_cas_71762() {
        use crate::pane::UserInputKind;

        let mut pane = Pane::director("composer-replies", 10, 40).expect("create pane");
        pane.harness = SupervisorCli::Agy;
        // Input split right after its Esc continues it, however slowly the test runs.
        pane.escape_wait = std::time::Duration::from_secs(3600);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let deliver = |bytes: &[u8], kind| {
            rt.block_on(async {
                let _ = pane.deliver_user_input(bytes, kind).await;
            })
        };
        let send = |bytes: &[u8]| deliver(bytes, UserInputKind::KeyStream);

        for reply in [
            b"\x1bP>|xterm.js(9.99.0)\x1b\\".as_slice(),
            b"\x1b]11;rgb:1e1e/1e1e/2e2e\x07".as_slice(),
            b"\x1b]11;rgb:1e1e/1e1e/2e2e\x1b\\".as_slice(),
        ] {
            send(reply);
            assert!(!pane.is_composer_dirty(), "reply {reply:?} typed nothing");
        }

        // A real draft keeps its known length through a reply.
        send(b"hi");
        send(b"\x1b]11;rgb:1e1e/1e1e/2e2e\x07");
        assert!(pane.is_composer_dirty(), "the draft is still there");
        send(b"\x7f\x7f");
        assert!(!pane.is_composer_dirty(), "the reply did not change the draft length");

        // Text typed in the same chunk, or a string never closed, still protects.
        send(b"\x1b]11;rgb:1e1e/1e1e/2e2e\x07hi");
        assert!(pane.is_composer_dirty(), "text after a reply is a draft");
        send(b"\x15");
        send(b"\x1b]11;rgb:1e1e");
        assert!(pane.is_composer_dirty(), "an unterminated string stays protected");
        send(b"\r");
        assert!(!pane.is_composer_dirty(), "Enter submits and clears");

        // cas-1837: terminal input is one stream. However it is split, even right
        // after its Esc and across the typed and raw routes, a reply, focus or wheel
        // report, agy's Shift+Up/Down transcript scroll or an empty paste keeps the
        // draft's length, an encoded Ctrl+U clears it, and a cursor move, a meta key,
        // an encoded yank or pasted text leaves it protected.
        for (input, dirty) in [
            (b"\x1bP>|xterm.js(9.99.0)\x1b\\".as_slice(), false),
            (b"\x1b]11;rgb:1e1e/1e1e/2e2e\x07".as_slice(), false),
            (b"\x1b[?2026;2$y".as_slice(), false),
            (b"\x1b[24;80R".as_slice(), false),
            (b"\x1b[I\x1b[O".as_slice(), false),
            (b"\x1b[<64;2;2M\x1b[<65;2;2M\x1b[<65;2;2M".as_slice(), false),
            (b"\x1b[200~\x1b[201~".as_slice(), false),
            (b"\x1b[117;5u".as_slice(), false),
            (b"\x1b[1;2A\x1b[1;2B".as_slice(), false),
            (b"\x1b[D".as_slice(), true),
            (b"\x1bb".as_slice(), true),
            (b"\x1b[<0;5;5M".as_slice(), true),
            (b"\x1b[121;5u".as_slice(), true),
            (b"\x1b[200~x\x1b[201~".as_slice(), true),
        ] {
            for split in 0..input.len() {
                let (head, tail) = input.split_at(split);
                send(b"hi");
                send(head);
                if split.is_multiple_of(2) {
                    send(tail);
                } else {
                    pane.observe_raw_client_input(tail);
                }
                send(b"\x7f\x7f");
                assert_eq!(pane.is_composer_dirty(), dirty, "{head:?} then {tail:?}");
                send(b"\x15");
            }
        }

        // A lone Esc known whole is the Esc key: raw from an attached client that waited it
        // out, or a command's Cancel. It clears the draft, and OK typed right after it is a new draft.
        for raw in [true, false] {
            send(b"hi");
            if raw {
                pane.observe_raw_client_input(b"\x1b");
            } else {
                deliver(b"\x1b", UserInputKind::Key);
            }
            assert!(!pane.is_composer_dirty(), "the Esc key clears the draft");
            send(b"O");
            send(b"K");
            assert!(pane.is_composer_dirty(), "OK typed after it is a draft");
            send(b"\x7f\x7f");
            assert!(!pane.is_composer_dirty(), "of known length, not the rest of an SS3 key");
        }

        // A paste shows that the keystream Esc before it was the Esc key, so that Esc never
        // erases the pasted text.
        send(b"hi");
        send(b"\x1b");
        deliver(b"\x1b[200~x\x1b[201~", UserInputKind::StructuredPaste);
        send(b"\x7f\x7f");
        assert!(pane.is_composer_dirty(), "the pasted text is still a draft");
    }

    /// Regression (cas-ebc1 final review): the OSC 8 feed-time gate must detect
    /// a hyperlink introducer split across 3+ tiny feed chunks. The old carry
    /// logic kept the tail of the NEW chunk only, dropping earlier carried
    /// bytes ("\x1b" then "]" lost the ESC).
    #[test]
    fn test_hyperlink_gate_detects_introducer_split_across_many_feeds() {
        let mut pane = Pane::director("osc8-split", 4, 40).expect("create pane");
        assert!(!pane.has_hyperlinks());
        for chunk in [
            b"\x1b".as_ref(),
            b"]".as_ref(),
            b"8".as_ref(),
            b";".as_ref(),
        ] {
            pane.feed(chunk).expect("feed chunk");
        }
        assert!(
            pane.has_hyperlinks(),
            "introducer split across 4 single-byte feeds must set has_hyperlinks"
        );

        // Non-link control sequences never set the flag.
        let mut plain = Pane::director("osc8-plain", 4, 40).expect("create pane");
        for chunk in [
            b"\x1b".as_ref(),
            b"[".as_ref(),
            b"1m".as_ref(),
            b"hi".as_ref(),
        ] {
            plain.feed(chunk).expect("feed chunk");
        }
        assert!(!plain.has_hyperlinks());
    }

    /// cas-ac97 (GH #1153): pane output growth after a normal inject is NOT
    /// evidence that the recipient took a turn.
    ///
    /// The child never reads its input: `sleep` stands in for a harness whose
    /// composer swallowed the payload (lost submit CR, modal screen, wedged
    /// TUI). The kernel tty line discipline still echoes every injected byte
    /// back through the PTY master, so `bytes_received` climbs by at least the
    /// payload length while no turn ever starts. The delivered-unsurfaced
    /// watchdog (cas-6e76, GH #224) used exactly that growth as its "observed"
    /// verdict, so it retired on the echo and never nudged or flagged the
    /// stuck worker.
    #[test]
    fn injected_echo_grows_pane_output_without_any_turn() {
        let config = crate::pty::PtyConfig {
            command: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                "printf 'casac97-ready\\n'; exec sleep 30".to_string(),
            ],
            cwd: Some(std::env::temp_dir()),
            env: vec![],
            env_remove: vec![],
            rows: 24,
            cols: 80,
        };
        let pty = crate::pty::Pty::spawn("cas-ac97-echo", config).expect("spawn real pty");
        let mut pane = Pane::with_pty(
            "cas-ac97-echo",
            PaneKind::Worker,
            pty,
            24,
            80,
            SupervisorCli::Codex,
        )
        .expect("wrap pty in pane");
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");

        let banner_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while pane.bytes_received() == 0 && std::time::Instant::now() < banner_deadline {
            let _ = pane.drain_output();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let before = pane.bytes_received();
        assert!(before > 0, "the stand-in must print its ready banner");

        let payload = "Message from supervisor: cas-ac97 assignment that never becomes a turn";
        let receipt = rt.block_on(async { pane.inject_prompt_tracked(payload) })
            .expect("inject into an idle pane");

        // Observe the real submit receipt and echoed bytes, not a guessed settle.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut echoed = Vec::new();
        while std::time::Instant::now() < deadline {
            let (bytes, _) = pane.drain_output();
            echoed.extend_from_slice(&bytes);
            if receipt.result().is_some() && pane.bytes_received() - before >= payload.len() as u64 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(matches!(receipt.result(), Some(Ok(()))), "physical payload and submit completion");
        let after = pane.bytes_received();
        eprintln!(
            "[cas-ac97] bytes_received before={before} after={after} delta={} echoed={:?}",
            after - before,
            String::from_utf8_lossy(&echoed)
        );
        assert!(
            !pane.has_exited(),
            "the recipient is alive and idle; it never started a turn"
        );
        assert!(
            after - before >= payload.len() as u64,
            "the line-discipline echo alone grows pane output by the payload size, \
             which is why byte growth cannot prove that a turn started"
        );
    }
    #[tokio::test]
    async fn cas_0df9_inject_receipt_waits_for_payload_and_submit() {
        let pty = crate::pty::Pty::spawn(
            "cas-0df9-receipt",
            crate::pty::PtyConfig {
                command: "/bin/sh".into(),
                args: vec!["-c".into(), "exec cat >/dev/null".into()],
                cwd: Some(std::env::temp_dir()),
                env: vec![],
                env_remove: vec![],
                rows: 24,
                cols: 80,
            },
        )
        .unwrap();
        let pane = Pane::with_pty(
            "cas-0df9-receipt",
            PaneKind::Worker,
            pty,
            24,
            80,
            SupervisorCli::Claude,
        )
        .unwrap();
        let gate = crate::submit_gate::SubmitGate::new();
        crate::submit_gate::hold_next_submit(pane.id(), gate.clone());
        let receipt = pane
            .inject_prompt_tracked("[cas #42 peer-supervisor] complete body")
            .unwrap();
        pane.input_drained_for_test();
        assert!(
            receipt.result().is_none(),
            "written payload without a submit is not Delivered"
        );
        assert_eq!(receipt.submitted_at(), None, "nothing is submitted before its CR");
        let opened = std::time::Instant::now();
        gate.open();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while receipt.result().is_none() && tokio::time::Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            receipt.result(),
            Some(Ok(())),
            "both physical writes completed"
        );
        assert!(!pane.inject_submit_pending());
        // cas-b8ab: the submit time is the CR's own write, not the typing's.
        assert!(receipt.submitted_at().is_some_and(|(at, _)| at >= opened));
        struct Held(std::sync::mpsc::Receiver<()>);
        impl std::io::Write for Held {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.recv().map_err(std::io::Error::other)?;
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (release, held) = std::sync::mpsc::channel();
        pane.replace_pty_writer_for_test(Box::new(Held(held))).await.unwrap();
        let key = pane.deliver_panel_key(b"r").await.unwrap();
        assert_eq!(key.submitted_at(), None, "a queued panel key has not reached the pane");
        let opened = std::time::Instant::now();
        release.send(()).unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while key.result().is_none() && tokio::time::Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert_eq!(key.result(), Some(Ok(())));
        assert!(key.submitted_at().is_some_and(|(at, _)| at >= opened));
        struct RefuseEnter;
        impl std::io::Write for RefuseEnter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if buf.contains(&b'\r') {
                    return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "enter refused"));
                }
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        pane.replace_pty_writer_for_test(Box::new(RefuseEnter)).await.unwrap();
        let failed = pane.inject_prompt_tracked("second body").unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while failed.result().is_none() && tokio::time::Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert!(matches!(failed.result(), Some(Err(_))));
        assert_eq!(failed.submitted_at(), None, "a failed CR submitted nothing");
        assert!(pane.deliver_panel_key(b"\x1b").await.is_err(), "a failed pane takes no panel key");
    }
}
