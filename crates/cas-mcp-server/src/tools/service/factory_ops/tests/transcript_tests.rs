use super::*;

// --- cas-900b: glob-first transcript resolution -------------------------

#[test]
fn resolve_transcript_returns_resolved_on_unique_match() {
    // cas-900b AC (1): unique match → Resolved with the real on-disk path.
    let (_tmp, projects) = fake_projects_dir(&[
        ("-home-alice-workspace-one", &[TEST_SESSION]),
        ("-home-alice-workspace-two", &["other-session-zzz"]),
    ]);
    let got = resolve_transcript(
        Some(&projects),
        Some("/home/alice/workspace/one"),
        TEST_SESSION,
        cas_mux::SupervisorCli::Claude,
    );
    let expected_path = projects
        .join("-home-alice-workspace-one")
        .join(format!("{TEST_SESSION}.jsonl"));
    assert_eq!(got, TranscriptResolution::Resolved(expected_path));
}

#[test]
fn resolve_transcript_returns_synthesized_on_no_match() {
    // cas-900b AC (2): no match → Synthesized fallback, preserves
    // legacy reconstruct semantics.
    let (_tmp, projects) = fake_projects_dir(&[("-home-alice-workspace-one", &["unrelated"])]);
    let got = resolve_transcript(
        Some(&projects),
        Some("/home/alice/workspace/one"),
        TEST_SESSION,
        cas_mux::SupervisorCli::Claude,
    );
    let expected = synthesized_transcript_path("/home/alice/workspace/one", TEST_SESSION);
    assert_eq!(got, TranscriptResolution::Synthesized(expected));
}

#[test]
fn resolve_transcript_returns_ambiguous_on_multiple_matches() {
    // cas-900b AC (3): multiple matches → Ambiguous with all paths
    // surfaced for the supervisor to pick.
    let (_tmp, projects) = fake_projects_dir(&[
        ("-home-alice-workspace-one", &[TEST_SESSION]),
        ("-home-alice-workspace-two", &[TEST_SESSION]),
    ]);
    let got = resolve_transcript(
        Some(&projects),
        Some("/home/alice/workspace/one"),
        TEST_SESSION,
        cas_mux::SupervisorCli::Claude,
    );
    match got {
        TranscriptResolution::Ambiguous {
            mut matches,
            synthesized,
            truncated,
        } => {
            assert!(!truncated, "2 < MAX_TRANSCRIPT_CANDIDATES");
            // Sort for deterministic comparison (glob order is
            // filesystem-dependent — cas-900b testing P3).
            matches.sort();
            let mut expected: Vec<_> = vec![
                projects
                    .join("-home-alice-workspace-one")
                    .join(format!("{TEST_SESSION}.jsonl")),
                projects
                    .join("-home-alice-workspace-two")
                    .join(format!("{TEST_SESSION}.jsonl")),
            ];
            expected.sort();
            assert_eq!(matches, expected);
            assert_eq!(
                synthesized,
                synthesized_transcript_path("/home/alice/workspace/one", TEST_SESSION)
            );
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }
}

#[test]
fn resolve_transcript_handles_unicode_clone_path() {
    // The whole point of cas-900b: a unicode cwd that the legacy
    // reconstruct would still escape (char-by-char, preserving the
    // codepoint) BUT the real CC escape might differ. With glob-first,
    // we don't care what escape CC chose — if the file exists, we find
    // it via session_id alone.
    let (_tmp, projects) = fake_projects_dir(&[("-home-usér-projet-café", &[TEST_SESSION])]);
    let got = resolve_transcript(
        Some(&projects),
        Some("/home/usér/projet/café"),
        TEST_SESSION,
        cas_mux::SupervisorCli::Claude,
    );
    let expected_path = projects
        .join("-home-usér-projet-café")
        .join(format!("{TEST_SESSION}.jsonl"));
    assert_eq!(got, TranscriptResolution::Resolved(expected_path));
}

#[test]
fn resolve_transcript_no_projects_dir_is_synthesized() {
    // If we can't resolve the home dir (shouldn't happen in practice),
    // the function still returns a usable Synthesized fallback.
    let got = resolve_transcript(
        None,
        Some("/home/alice/x"),
        TEST_SESSION,
        cas_mux::SupervisorCli::Claude,
    );
    let expected = synthesized_transcript_path("/home/alice/x", TEST_SESSION);
    assert_eq!(got, TranscriptResolution::Synthesized(expected));
}

#[test]
fn resolve_transcript_no_clone_path_falls_back_to_placeholder() {
    // When clone_path is None (worker registered without cwd metadata),
    // the Synthesized arm carries the placeholder label instead of a
    // reconstructed path.
    let (_tmp, projects) = fake_projects_dir(&[]);
    let got = resolve_transcript(
        Some(&projects),
        None,
        TEST_SESSION,
        cas_mux::SupervisorCli::Claude,
    );
    let expected = synthesized_unknown_clone_path(TEST_SESSION);
    assert_eq!(got, TranscriptResolution::Synthesized(expected));
}

#[test]
fn synthesized_grok_path_url_encodes_cwd() {
    // Grok URL-encodes the cwd (task description, VERIFIED) — a
    // structurally different escape scheme from Claude's
    // non-alphanumeric→'-' collapse. Pin the exact encoding contract.
    let clone = "/home/alice/workspace one";
    let session = "064e7b23-331d-4dae-9c6a-721cbbe9c024";
    let got = synthesized_grok_transcript_path(clone, session);
    assert_eq!(
        got,
        format!("~/.grok/sessions/%2Fhome%2Falice%2Fworkspace%20one/{session}/updates.jsonl")
    );
}

#[test]
fn resolve_grok_transcript_returns_synthesized_on_no_match() {
    let session = "grok-session-0000-0000-000000000000";
    let (_tmp, sessions) = fake_grok_sessions_dir(&[("some-dir", &["unrelated-session"])]);
    let got = resolve_transcript(
        Some(&sessions),
        Some("/home/alice/workspace"),
        session,
        cas_mux::SupervisorCli::Grok,
    );
    let expected = synthesized_grok_transcript_path("/home/alice/workspace", session);
    assert_eq!(got, TranscriptResolution::Synthesized(expected));
}

#[test]
fn resolve_grok_transcript_returns_ambiguous_on_multiple_matches() {
    let session = "grok-session-0000-0000-000000000000";
    let (_tmp, sessions) =
        fake_grok_sessions_dir(&[("dir-one", &[session]), ("dir-two", &[session])]);
    let got = resolve_transcript(
        Some(&sessions),
        Some("/home/alice/workspace"),
        session,
        cas_mux::SupervisorCli::Grok,
    );
    match got {
        TranscriptResolution::Ambiguous {
            mut matches,
            truncated,
            ..
        } => {
            assert!(!truncated);
            matches.sort();
            let mut expected = vec![
                sessions.join("dir-one").join(session).join("updates.jsonl"),
                sessions.join("dir-two").join(session).join("updates.jsonl"),
            ];
            expected.sort();
            assert_eq!(matches, expected);
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }
}

#[test]
fn resolve_grok_transcript_no_sessions_dir_is_synthesized() {
    let session = "grok-session-0000-0000-000000000000";
    let got = resolve_transcript(
        None,
        Some("/home/alice/x"),
        session,
        cas_mux::SupervisorCli::Grok,
    );
    let expected = synthesized_grok_transcript_path("/home/alice/x", session);
    assert_eq!(got, TranscriptResolution::Synthesized(expected));
}

#[test]
fn resolve_grok_transcript_no_clone_path_falls_back_to_placeholder() {
    let session = "grok-session-0000-0000-000000000000";
    let (_tmp, sessions) = fake_grok_sessions_dir(&[]);
    let got = resolve_transcript(Some(&sessions), None, session, cas_mux::SupervisorCli::Grok);
    let expected = synthesized_unknown_grok_clone_path(session);
    assert_eq!(got, TranscriptResolution::Synthesized(expected));
}

#[test]
fn default_grok_sessions_dir_honors_grok_home_override() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("GROK_HOME", "/custom/grok/home");
    let got = default_grok_sessions_dir();
    assert_eq!(
        got,
        Some(std::path::PathBuf::from("/custom/grok/home/sessions"))
    );
}

#[test]
fn grok_sessions_dir_comes_from_the_workers_environment_not_ours_cas_3254() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("GROK_HOME", "/supervisor/grok");

    assert_eq!(
        grok_sessions_dir_from_environ(b"PATH=/bin\0GROK_HOME=/worker/grok\0HOME=/home/w\0"),
        Some(std::path::PathBuf::from("/worker/grok/sessions")),
    );
    assert_eq!(
        grok_sessions_dir_from_environ(b"HOME=/home/w\0"),
        Some(std::path::PathBuf::from("/home/w/.grok/sessions")),
        "no GROK_HOME in the worker's environment: its HOME, never ours"
    );
    assert_eq!(grok_sessions_dir_from_environ(b"GROK_HOME=\0PATH=/bin\0"), None);
}

// --- cas-9e81 (GH #177): transcripts written under a non-default
// CLAUDE_CONFIG_DIR must still resolve. A two-subscription factory runs
// panes under `~/.claude-alt`; the single hardcoded `~/.claude/projects`
// root returned None for every one of them, and the daemon's wake gate
// reads an unresolvable transcript as "tool call in flight" — a silent,
// permanent refusal to wake that recipient.

#[test]
fn claude_projects_dirs_include_the_alternate_config_dir() {
    let home = std::path::Path::new("/home/alice");
    let dirs = claude_projects_dirs_from(Some(home), Some("~/.claude-alt"));
    assert_eq!(
        dirs,
        vec![
            std::path::PathBuf::from("/home/alice/.claude/projects"),
            std::path::PathBuf::from("/home/alice/.claude-alt/projects"),
        ],
        "both the default and the active CLAUDE_CONFIG_DIR must be searched"
    );

    // No override, or an override that IS the default: exactly one root.
    assert_eq!(
        claude_projects_dirs_from(Some(home), None),
        vec![std::path::PathBuf::from("/home/alice/.claude/projects")]
    );
    assert_eq!(
        claude_projects_dirs_from(Some(home), Some("~/.claude")),
        vec![std::path::PathBuf::from("/home/alice/.claude/projects")]
    );
}

#[test]
fn a_transcript_under_the_alternate_config_dir_resolves() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let default_root = tmp.path().join(".claude").join("projects");
    let alt_root = tmp.path().join(".claude-alt").join("projects");
    let clone = "/home/alice/work/.cas/worktrees/warm-stork-30";
    let slug = escaped_project_slug(clone);
    std::fs::create_dir_all(alt_root.join(&slug)).unwrap();
    std::fs::create_dir_all(default_root.join("some-other-project")).unwrap();
    let transcript = alt_root.join(&slug).join(format!("{TEST_SESSION}.jsonl"));
    std::fs::write(&transcript, b"{}\n").unwrap();

    // The default root alone — the pre-cas-9e81 behavior — finds nothing.
    assert!(
        transcript_path_from_resolution(resolve_transcript(
            Some(&default_root),
            Some(clone),
            TEST_SESSION,
            cas_mux::SupervisorCli::Claude,
        ))
        .is_none(),
        "precondition: the session is not under the default config dir"
    );

    let got = transcript_path_from_resolution(resolve_transcript_in_roots(
        &[default_root, alt_root],
        Some(clone),
        TEST_SESSION,
        cas_mux::SupervisorCli::Claude,
    ));
    assert_eq!(
        got.as_deref(),
        Some(transcript.as_path()),
        "searching every known projects root must find the real transcript"
    );
}

#[test]
fn multi_root_resolution_does_not_double_count_a_repeated_root() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("projects");
    let clone = "/home/alice/work";
    let slug = escaped_project_slug(clone);
    std::fs::create_dir_all(root.join(&slug)).unwrap();
    let transcript = root.join(&slug).join(format!("{TEST_SESSION}.jsonl"));
    std::fs::write(&transcript, b"{}\n").unwrap();

    // The same root twice must resolve, not degrade into `Ambiguous`.
    let got = resolve_transcript_in_roots(
        &[root.clone(), root],
        Some(clone),
        TEST_SESSION,
        cas_mux::SupervisorCli::Claude,
    );
    assert_eq!(got, TranscriptResolution::Resolved(transcript));
}

#[test]
fn default_codex_sessions_dir_honors_codex_home_override() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CODEX_HOME", "/custom/codex/home");
    let got = default_codex_sessions_dir();
    assert_eq!(
        got,
        Some(std::path::PathBuf::from("/custom/codex/home/sessions"))
    );
}

#[tokio::test]
async fn cas_3963_worker_status_flags_old_mcp_against_installed_binary() {
    use cas_store::{AgentStore, HistoryStore, SqliteHistoryStore};
    let temp = tempfile::tempdir().unwrap();
    let bin = temp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cas = bin.join("cas");
    std::fs::write(&cas, "#!/bin/sh\necho 'cas 9.99.2'\n").unwrap();
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cas, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
        ("PATH", &path), ("CAS_FACTORY_SESSION", "release-session"),
    ]);
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let daemon = Child(crate::bounded_process::Command::new("sleep").arg("30").spawn().unwrap());
    let (hash, _) = cas_factory_ops::host::host().build_identity();
    let mut epoch = crate::history::epochs::current_daemon_epoch(&chrono::Utc::now().to_rfc3339(), Some(hash));
    epoch.pid = Some(daemon.0.id().into());
    epoch.version = Some("9.99.1".into());
    SqliteHistoryStore::open(&root).unwrap().record_epoch(&epoch).unwrap();
    let mut worker = cas_types::Agent::new_with_role(
        "release-worker-id".into(), "release-worker".into(), cas_types::AgentRole::Worker,
    );
    worker.factory_session = Some("release-session".into());
    worker.pid = Some(std::process::id());
    crate::mcp::daemon::stamp_pid_fingerprint(&mut worker, std::process::id());
    crate::store::open_agent_store(&root).unwrap().register(&worker).unwrap();
    assert_ne!(worker.pid, Some(daemon.0.id()));
    let banner = crate::factory_binary_skew::supervisor_banner(&root, Some("release-session")).unwrap();
    assert!(banner.contains("release-worker") && banner.contains("9.99.1 [STALE"), "{banner}");
    let core = CasCore::with_daemon(root, None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request = serde_json::from_value(serde_json::json!({"action":"worker_status","summary":true})).unwrap();
    let output = response_text(service.factory_worker_status(request).await.unwrap());
    assert!(output.contains("Factory MCP versions (installed 9.99.2)"), "{output}");
    assert!(output.contains("release-worker (Worker") && output.contains("9.99.1 [STALE"), "{output}");
}

/// Characterization for cas-fa69: worker_status resolves its live
/// activity/context/in-flight path through `transcript_path_fast`.
/// A real Codex rollout exists and is discoverable by the established
/// cwd-aware resolver, so that production path must return it too.
#[test]
fn worker_status_transcript_path_resolves_codex_rollout_by_cwd() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let clone = "/home/pippenz/Petrastella/ozer/.cas/worktrees/worker-android";
    let rel =
        "2026/07/21/rollout-2026-07-21T08-38-21-019f84af-3121-7950-ba14-b01db2dad6c7.jsonl";
    let (tmp, sessions) = fake_codex_sessions_dir(&[(rel, clone)]);
    env.set("CODEX_HOME", tmp.path());
    let got = worker_status_transcript_path(
        Some(clone),
        "codex-worker-android-2f828ac6-deadbeefcafe",
        cas_mux::SupervisorCli::Codex,
    );
    assert_eq!(got, Some(sessions.join(rel)));
}

/// cas-8a55: the seam between the pure scanner and a registered worker.
#[test]
fn a_registered_codex_worker_whose_first_turn_was_unauthorized_reads_as_an_account_failure() {
    // The seam between the pure scanner and a real registered worker: the
    // agent's spawn-time CODEX_HOME has to reach the rollout, and the
    // rollout's terminal turn has to reach the supervisor as evidence.
    let clone = "/tmp/cas-8a55-unauthorized-worker";
    let rel = "2026/09/03/rollout-2026-09-03T14-12-58-unauthorized.jsonl";
    let (account_home, sessions) = fake_codex_sessions_dir(&[(rel, clone)]);
    let account_dir = account_home.path().to_str().expect("utf-8 account home");
    let rollout = sessions.join(rel);
    let mut contents = std::fs::read_to_string(&rollout).expect("fixture rollout");
    contents.push_str(
        "\n{\"timestamp\":\"2026-09-03T14:13:01.000Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"last_agent_message\":null,\"error\":{\"message\":\"Your access token could not be refreshed because your refresh token was revoked. Please log out and sign in again.\",\"codex_error_info\":\"unauthorized\"}}}\n",
    );
    std::fs::write(&rollout, contents).expect("write rollout");

    let mut agent = cas_types::Agent::new(
        "codex-zen-eagle-20-session".to_string(),
        "zen-eagle-20".to_string(),
    );
    agent
        .metadata
        .insert("worker_cli".to_string(), "codex".to_string());
    agent
        .metadata
        .insert("clone_path".to_string(), clone.to_string());
    agent
        .metadata
        .insert("worker_account_dir".to_string(), account_dir.to_string());

    let evidence = worker_auth_failure_evidence(account_home.path(), &agent);
    let crate::factory_auth_health::AuthFailureEvidence::Failed { message, .. } = evidence
    else {
        panic!("a revoked-token first turn must read as an account failure: {evidence:?}");
    };
    assert!(message.contains("refresh token was revoked"), "{message}");
    assert_eq!(worker_account_dir(&agent).as_deref(), Some(account_dir));
}

/// cas-66fd: the supervisor normally runs under its own (often default)
/// CODEX_HOME.  A worker's persisted spawn account must win, otherwise
/// worker_status, is-wedged, and debug all report its live rollout as
/// unresolved despite a fresh named-account transcript on disk.
#[test]
fn codex_worker_account_dir_resolves_its_own_rollout_not_supervisor_home() {
    let clone = "/tmp/cas-66fd-named-account-worker";
    let rel = "2026/08/18/rollout-2026-08-18T17-22-01-live.jsonl";
    let (account_home, sessions) = fake_codex_sessions_dir(&[(rel, clone)]);
    let account_dir = account_home.path().to_str().expect("utf-8 account home");
    // macOS temp roots can be spelled /var or /private/var; compare the real file.
    let expected_rollout = sessions.join(rel).canonicalize().unwrap();

    let resolved = resolve_worker_transcript_path_for_account(
        Some(clone),
        "codex-kind-owl-71-session",
        cas_mux::SupervisorCli::Codex,
        Some(account_dir),
    );
    assert_eq!(resolved, Some(expected_rollout.clone()));

    let status_path = worker_status_transcript_path_for_account(
        Some(clone),
        "codex-kind-owl-71-session",
        cas_mux::SupervisorCli::Codex,
        Some(account_dir),
    );
    assert_eq!(status_path, Some(expected_rollout.clone()));

    let mut agent = cas_types::Agent::new(
        "codex-kind-owl-71-session".to_string(),
        "kind-owl-71".to_string(),
    );
    agent
        .metadata
        .insert("worker_cli".to_string(), "codex".to_string());
    agent
        .metadata
        .insert("clone_path".to_string(), clone.to_string());
    agent
        .metadata
        .insert("worker_account_dir".to_string(), account_dir.to_string());
    assert_eq!(
        worker_transcript_path_for_agent(account_home.path(), &agent),
        Some(expected_rollout),
        "the registered worker's spawn-time CODEX_HOME must reach all agent-aware callers"
    );
}

/// cas-7b23 (GH #2295): delivery reads a Claude worker's transcript under
/// its spawn-time account; `is-wedged` ran from a supervisor on another
/// account and reported it `<unresolved>` with no call in flight. Both must
/// name the same file.
#[test]
fn claude_worker_account_dir_resolves_the_transcript_delivery_reads_cas_7b23() {
    let account = tempfile::tempdir().unwrap();
    let clone = "/tmp/cas-7b23-claude-worker";
    let session = "7b23c0de-0000-4000-8000-000000000001";
    let dir = account.path().join("projects").join(escaped_project_slug(clone));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{session}.jsonl"));
    std::fs::write(&file, "{}\n").unwrap();
    let account_dir = account.path().to_str().expect("utf-8 account dir");

    let delivery = worker_status_transcript_path_for_account(
        Some(clone),
        session,
        cas_mux::SupervisorCli::Claude,
        Some(account_dir),
    );
    assert_eq!(delivery, Some(file.canonicalize().unwrap()));
    assert_eq!(
        resolve_worker_transcript_path_for_account(
            Some(clone),
            session,
            cas_mux::SupervisorCli::Claude,
            Some(account_dir),
        ),
        delivery
    );
}

#[test]
fn worker_status_transcript_path_rejects_synthesized_codex_path() {
    let (_tmp, sessions) = fake_codex_sessions_dir(&[]);
    let got = worker_status_codex_transcript_path_in(
        Some(&sessions),
        Some("/tmp/no-such-worker"),
        "codex-worker-missing",
    );
    assert_eq!(
        got, None,
        "a synthesized rollout path is not evidence that the rollout exists"
    );
}

#[test]
fn worker_status_transcript_path_rejects_ambiguous_codex_cwd_matches() {
    let synthesized = "not-real".to_string();
    assert_eq!(
        worker_status_codex_path_from_resolution(TranscriptResolution::Ambiguous {
            matches: vec!["worker.jsonl".into(), "exec.jsonl".into()],
            synthesized,
            truncated: false,
        }),
        None,
        "worker_status must never invent a selection for Ambiguous resolution"
    );
}

#[test]
fn resolve_codex_transcript_prefers_cli_rollout_over_exec_in_same_cwd() {
    let clone = "/tmp/codex-worker-with-exec";
    let worker_rel = "2026/07/28/rollout-2026-07-28T07-59-08-worker.jsonl";
    let exec_rel = "2026/07/28/rollout-2026-07-28T08-03-58-codex-exec.jsonl";
    let (_tmp, sessions) = fake_codex_sessions_dir_with_metadata(&[
        (worker_rel, clone, "codex-tui", "cli"),
        (exec_rel, clone, "codex_exec", "exec"),
    ]);

    assert_eq!(
        resolve_codex_transcript(Some(&sessions), Some(clone), "codex-worker-cas-session",),
        TranscriptResolution::Resolved(sessions.join(worker_rel))
    );
}

#[test]
fn resolve_codex_transcript_ignores_several_exec_rollouts() {
    let clone = "/tmp/codex-worker-with-several-execs";
    let worker_rel = "2026/07/28/rollout-2026-07-28T07-59-08-worker.jsonl";
    let (_tmp, sessions) = fake_codex_sessions_dir_with_metadata(&[
        (worker_rel, clone, "codex-tui", "cli"),
        (
            "2026/07/28/rollout-2026-07-28T08-03-58-exec-one.jsonl",
            clone,
            "codex_exec",
            "exec",
        ),
        (
            "2026/07/28/rollout-2026-07-28T08-05-12-exec-two.jsonl",
            clone,
            "codex_exec",
            "exec",
        ),
        (
            "2026/07/28/rollout-2026-07-28T08-08-44-exec-three.jsonl",
            clone,
            "codex_exec",
            "exec",
        ),
    ]);

    assert_eq!(
        resolve_codex_transcript(Some(&sessions), Some(clone), "codex-worker-cas-session",),
        TranscriptResolution::Resolved(sessions.join(worker_rel))
    );
}

#[test]
fn resolve_codex_transcript_uses_freshest_cli_rollout_for_reused_cwd() {
    let clone = "/tmp/reused-codex-worker";
    let old_rel = "2026/07/27/rollout-2026-07-27T07-59-08-old-cli.jsonl";
    let current_rel = "2026/07/28/rollout-2026-07-28T08-03-58-current-cli.jsonl";
    let (_tmp, sessions) = fake_codex_sessions_dir_with_metadata(&[
        (old_rel, clone, "codex-tui", "cli"),
        (current_rel, clone, "codex-tui", "cli"),
    ]);
    let old_rollout = sessions.join(old_rel);
    let current_rollout = sessions.join(current_rel);
    filetime::set_file_mtime(
        &old_rollout,
        filetime::FileTime::from_system_time(
            std::time::SystemTime::now() - std::time::Duration::from_secs(60),
        ),
    )
    .unwrap();

    assert_eq!(
        resolve_codex_transcript(Some(&sessions), Some(clone), "codex-worker-cas-session",),
        TranscriptResolution::Resolved(current_rollout),
        "worktree reuse leaves old CLI rollouts at the same cwd; the current worker is the freshest CLI session"
    );
}

#[test]
fn worker_status_activity_does_not_latch_onto_active_exec_rollout() {
    use std::io::Write;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let clone = "/tmp/codex-worker-active-exec";
    let worker_rel = "2026/07/28/rollout-2026-07-28T07-59-08-worker.jsonl";
    let exec_rel = "2026/07/28/rollout-2026-07-28T08-03-58-active-exec.jsonl";
    let (tmp, sessions) = fake_codex_sessions_dir_with_metadata(&[
        (worker_rel, clone, "codex-tui", "cli"),
        (exec_rel, clone, "codex_exec", "exec"),
    ]);
    let worker = sessions.join(worker_rel);
    let exec = sessions.join(exec_rel);
    let worker_mtime = filetime::FileTime::from_system_time(
        std::time::SystemTime::now() - std::time::Duration::from_secs(2),
    );
    filetime::set_file_mtime(&worker, worker_mtime).unwrap();
    let mut active_exec = std::fs::OpenOptions::new()
        .append(true)
        .open(&exec)
        .unwrap();
    writeln!(
        active_exec,
        r#"{{"type":"response_item","payload":{{"type":"function_call","call_id":"exec-live","name":"shell"}}}}"#
    )
    .unwrap();

    env.set("CODEX_HOME", tmp.path());
    let path = worker_status_transcript_path(
        Some(clone),
        "codex-worker-cas-session",
        cas_mux::SupervisorCli::Codex,
    )
    .expect("the worker rollout must resolve despite the active exec child");
    assert_eq!(path, worker, "worker_status must not latch onto codex_exec");

    let events = vec![make_event(
        cas_types::EventType::WorkerGitCommit,
        "codex-worker-cas-session",
        10 * 60,
    )];
    let (age, _) = last_worker_activity_secs_with_transcript(
        &events,
        "codex-worker-cas-session",
        cas_mux::SupervisorCli::Codex,
        Some(&path),
    )
    .expect("the worker rollout mtime is activity evidence");
    assert!(
        age <= 5,
        "activity must track the live worker rollout: {age}"
    );
    assert!(
        !is_worker_stalled(true, Some(age), 300, false),
        "a worker active seconds ago must not be labelled STALLED"
    );
}

#[test]
fn codex_rollout_kind_uses_source_then_originator_fallback() {
    assert_eq!(
        CodexRolloutMetadata {
            source: Some("cli".into()),
            originator: Some("codex-tui".into()),
            ..Default::default()
        }
        .kind(),
        CodexRolloutKind::InteractiveCli
    );
    assert_eq!(
        CodexRolloutMetadata {
            source: Some("exec".into()),
            originator: Some("codex_exec".into()),
            ..Default::default()
        }
        .kind(),
        CodexRolloutKind::Exec
    );
    assert_eq!(
        CodexRolloutMetadata {
            originator: Some("codex_exec".into()),
            ..Default::default()
        }
        .kind(),
        CodexRolloutKind::Exec,
        "legacy rollouts without source must still exclude codex_exec"
    );
    assert_eq!(
        CodexRolloutMetadata {
            originator: Some("codex_cli".into()),
            ..Default::default()
        }
        .kind(),
        CodexRolloutKind::InteractiveCli,
        "legacy codex_cli originator remains a worker candidate"
    );
}

#[test]
fn worker_status_transcript_path_preserves_claude_resolution() {
    let home = tempfile::tempdir().unwrap();
    let clone = "/home/alice/project";
    let relative = synthesized_transcript_path(clone, TEST_SESSION)
        .strip_prefix("~/")
        .unwrap()
        .to_string();
    let expected = home.path().join(relative);
    std::fs::create_dir_all(expected.parent().unwrap()).unwrap();
    std::fs::write(&expected, b"").unwrap();
    let got = transcript_path_fast_in(home.path(), Some(clone), TEST_SESSION);
    assert_eq!(got, Some(expected));
}

#[test]
fn worker_status_transcript_path_preserves_grok_fast_path_behavior() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let session = "grok-session-0000-0000-000000000000";
    let (tmp, sessions) =
        fake_grok_sessions_dir(&[("%2Fhome%2Falice%2Fworkspace", &[session])]);
    let expected = sessions
        .join("%2Fhome%2Falice%2Fworkspace")
        .join(session)
        .join("updates.jsonl");
    env.set("GROK_HOME", tmp.path());

    // This test name is retained from cas-fa69, where AC7 deliberately
    // pinned Grok's then-unreviewed fast-path behavior to `None`.
    // cas-a9ea characterized the real on-disk layout and found that pin
    // preserved a defect: worker_status used a Claude path while
    // is-wedged resolved this Grok updates.jsonl. The legitimate new
    // contract is agreement through the shared harness-aware resolver.
    let worker_status_path = worker_status_transcript_path(
        Some("/home/alice/workspace"),
        session,
        cas_mux::SupervisorCli::Grok,
    );
    let wedged_path = resolve_worker_transcript_path(
        Some("/home/alice/workspace"),
        session,
        cas_mux::SupervisorCli::Grok,
    );

    assert_eq!(
        worker_status_path,
        Some(expected.clone()),
        "worker_status must resolve the real Grok updates.jsonl"
    );
    assert_eq!(
        worker_status_path, wedged_path,
        "worker_status and is-wedged must use the same Grok evidence path"
    );
    assert!(
        expected.with_file_name("signals.json").exists(),
        "the resolved updates.jsonl must retain its sibling signals.json \
             for harness-aware activity age"
    );
}

#[test]
fn worker_status_codex_rollout_drives_activity_and_in_flight_suppression() {
    use std::io::Write;

    let clone = "/tmp/codex-worker";
    let rel = "2026/07/28/rollout-2026-07-28T12-00-00-live.jsonl";
    let (_tmp, sessions) = fake_codex_sessions_dir(&[(rel, clone)]);
    let rollout = sessions.join(rel);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&rollout)
        .unwrap();
    writeln!(
        file,
        r#"{{"type":"response_item","payload":{{"type":"function_call","call_id":"call-live","name":"apply_patch"}}}}"#
    )
    .unwrap();

    let path = resolve_worker_transcript_path_in(
        Some(&sessions),
        Some(clone),
        "codex-worker-live",
        cas_mux::SupervisorCli::Codex,
    )
    .expect("worker_status must resolve the live rollout");
    let events = vec![make_event(
        cas_types::EventType::WorkerGitCommit,
        "codex-worker-live",
        10 * 60,
    )];
    let (age, _) = last_worker_activity_secs_with_transcript(
        &events,
        "codex-worker-live",
        cas_mux::SupervisorCli::Codex,
        Some(&path),
    )
    .expect("rollout mtime is activity evidence");
    assert!(
        age <= 5,
        "fresh rollout must beat the stale Cassy event: {age}"
    );

    let in_flight = crate::mcp::tools::service::factory_ops::transcript_evidence::transcript_has_in_flight_tool_call(
        &path,
        cas_mux::SupervisorCli::Codex,
    );
    assert!(in_flight, "unanswered Codex function call must be detected");
    assert!(
        !is_worker_stalled(true, Some(10 * 60), 300, in_flight),
        "in-flight rollout evidence must suppress the STALLED label"
    );
}

#[test]
fn resolve_codex_transcript_matches_by_rollout_uuid_in_filename() {
    let clone = "/tmp/other-worktree";
    let uuid = "019f84af-3121-7950-ba14-b01db2dad6c7";
    let rel = format!("2026/07/21/rollout-2026-07-21T08-38-21-{uuid}.jsonl");
    let (_tmp, sessions) = fake_codex_sessions_dir(&[(&rel, clone)]);
    // Even with a mismatched/missing clone_path match path, filename
    // UUID lookup works when the caller has the rollout id.
    let got = resolve_transcript(
        Some(&sessions),
        Some("/tmp/unrelated"),
        uuid,
        cas_mux::SupervisorCli::Codex,
    );
    let expected = sessions.join(rel);
    assert_eq!(got, TranscriptResolution::Resolved(expected));
}

#[test]
fn resolve_codex_transcript_synthesized_on_no_match() {
    let (_tmp, sessions) =
        fake_codex_sessions_dir(&[("2026/07/21/rollout-other.jsonl", "/tmp/other")]);
    let clone = "/tmp/missing-worker";
    let cas_session = "codex-worker-x-aaaa";
    let got = resolve_transcript(
        Some(&sessions),
        Some(clone),
        cas_session,
        cas_mux::SupervisorCli::Codex,
    );
    assert_eq!(
        got,
        TranscriptResolution::Synthesized(synthesized_codex_transcript_path(
            clone,
            cas_session
        ))
    );
}

#[test]
fn resolve_codex_transcript_no_sessions_dir_is_synthesized() {
    let clone = "/tmp/w";
    let session = "codex-worker-x-aaaa";
    let got = resolve_transcript(None, Some(clone), session, cas_mux::SupervisorCli::Codex);
    assert_eq!(
        got,
        TranscriptResolution::Synthesized(synthesized_codex_transcript_path(clone, session))
    );
}

#[test]
fn resolve_codex_transcript_no_clone_path_falls_back_to_placeholder() {
    let (_tmp, sessions) = fake_codex_sessions_dir(&[]);
    let session = "codex-worker-x-aaaa";
    let got = resolve_transcript(
        Some(&sessions),
        None,
        session,
        cas_mux::SupervisorCli::Codex,
    );
    assert_eq!(
        got,
        TranscriptResolution::Synthesized(synthesized_unknown_codex_clone_path(session))
    );
}

#[test]
fn codex_rollout_collection_is_bounded_and_reports_poll_cost() {
    let tmp = tempfile::tempdir().unwrap();
    let sessions = tmp.path().join("sessions");
    let day = sessions.join("2026/07/28");
    std::fs::create_dir_all(&day).unwrap();
    let count = MAX_CODEX_ROLLOUT_SCAN + 25;
    for index in 0..count {
        let path = day.join(format!("rollout-{index:04}.jsonl"));
        std::fs::write(
            path,
            format!(r#"{{"type":"session_meta","payload":{{"cwd":"/tmp/worker-{index}"}}}}"#),
        )
        .unwrap();
    }

    let started = std::time::Instant::now();
    let candidates = collect_codex_rollouts(&sessions);
    let elapsed = started.elapsed();
    eprintln!(
        "cas-fa69 resolver poll: {count} rollouts on disk, {} candidates retained, {}µs",
        candidates.len(),
        elapsed.as_micros()
    );
    assert_eq!(candidates.len(), MAX_CODEX_ROLLOUT_SCAN);
}

#[test]
fn idle_codex_session_tree_is_not_relisted_or_reopened() {
    let tmp = tempfile::tempdir().unwrap();
    let sessions = tmp.path().join("sessions");
    let day = sessions.join("2026/07/28");
    std::fs::create_dir_all(&day).unwrap();
    let meta = |cwd: &str| format!(
        "{{\"type\":\"session_meta\",\"payload\":{{\"cwd\":\"{cwd}\",\"source\":\"cli\"}}}}\n"
    );
    let live = day.join("rollout-live.jsonl");
    std::fs::write(&live, meta("/tmp/idle-worker")).unwrap();
    let settle = |dir: &std::path::Path| {
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::open(dir).unwrap().set_modified(past).unwrap();
        past
    };
    let mut settled = Vec::new();
    for dir in [&day, &sessions.join("2026/07"), &sessions.join("2026"), &sessions] {
        settled.push(settle(dir));
    }
    let resolve = || resolve_codex_transcript(Some(&sessions), Some("/tmp/idle-worker"), "unknown");
    assert!(matches!(resolve(), TranscriptResolution::Resolved(path) if path == live));

    // Codex never rewrites a session's first line, and a new session
    // always moves its directory's time. Neither change below is
    // visible until it does, so idle polls neither reopen nor relist.
    std::fs::write(&live, meta("/tmp/other-worker")).unwrap();
    let hidden = day.join("rollout-hidden.jsonl");
    std::fs::write(&hidden, meta("/tmp/hidden-worker")).unwrap();
    std::fs::File::open(&day).unwrap().set_modified(settled[0]).unwrap();
    // A minute of one-second polls.
    for _ in 0..60 {
        assert!(matches!(resolve(), TranscriptResolution::Resolved(ref path) if *path == live));
        assert!(!collect_codex_rollouts(&sessions).contains(&hidden));
    }
    std::fs::File::open(&day).unwrap().set_modified(std::time::SystemTime::now()).unwrap();
    assert!(collect_codex_rollouts(&sessions).contains(&hidden), "a moved directory is listed again");
}

#[test]
fn codex_worker_status_cache_amortizes_small_and_large_session_trees() {
    fn measure(count: usize) -> (u128, u128) {
        let tmp = tempfile::tempdir().unwrap();
        let sessions = tmp.path().join("sessions");
        let day = sessions.join("2026/07/28");
        std::fs::create_dir_all(&day).unwrap();
        let historical_mtime = filetime::FileTime::from_system_time(
            std::time::SystemTime::now() - std::time::Duration::from_secs(60),
        );
        for index in 0..count {
            let path = day.join(format!("rollout-history-{index:05}.jsonl"));
            std::fs::write(
                &path,
                format!(
                    r#"{{"type":"session_meta","payload":{{"cwd":"/tmp/history-{index}","originator":"codex-tui","source":"cli"}}}}"#
                ),
            )
            .unwrap();
            filetime::set_file_mtime(&path, historical_mtime).unwrap();
        }
        let clone = format!("/tmp/live-worker-{count}");
        let session_id = format!("codex-live-session-{count}");
        let live = day.join(format!("rollout-live-{count}.jsonl"));
        std::fs::write(
            &live,
            format!(
                r#"{{"type":"session_meta","payload":{{"cwd":"{clone}","originator":"codex-tui","source":"cli"}}}}"#
            ),
        )
        .unwrap();

        let cold_started = std::time::Instant::now();
        let resolved =
            worker_status_codex_transcript_path_in(Some(&sessions), Some(&clone), &session_id);
        let cold_micros = cold_started.elapsed().as_micros();
        assert_eq!(resolved, Some(live));

        let key = WorkerTranscriptCacheKey {
            cli: "codex",
            base_dirs: vec![sessions.clone()],
            clone_path: Some(clone.clone()),
            session_id: session_id.clone(),
        };
        let cached_at = worker_transcript_cache()
            .lock()
            .unwrap()
            .get(&key)
            .expect("cold lookup must populate cache")
            .resolved_at;
        let warm_started = std::time::Instant::now();
        for _ in 0..100 {
            assert!(
                worker_status_codex_transcript_path_in(
                    Some(&sessions),
                    Some(&clone),
                    &session_id,
                )
                .is_some()
            );
        }
        let warm_avg_nanos = warm_started.elapsed().as_nanos() / 100;
        let still_cached_at = worker_transcript_cache()
            .lock()
            .unwrap()
            .get(&key)
            .expect("warm lookup must retain cache entry")
            .resolved_at;
        assert_eq!(
            cached_at, still_cached_at,
            "warm worker_status/activity polls must not rerun resolution"
        );
        (cold_micros, warm_avg_nanos)
    }

    let (small_cold, small_warm) = measure(25);
    let (large_cold, large_warm) = measure(1_000);
    eprintln!(
        "cas-7182 resolver: small tree cold={small_cold}µs warm_avg={small_warm}ns; \
             large tree cold={large_cold}µs warm_avg={large_warm}ns"
    );
}

#[test]
fn codex_worker_status_cache_refreshes_after_ttl() {
    let clone = "/tmp/codex-cache-refresh";
    let session_id = "codex-cache-refresh-session";
    let first_rel = "2026/07/28/rollout-first.jsonl";
    let (_tmp, sessions) = fake_codex_sessions_dir(&[(first_rel, clone)]);
    let first = sessions.join(first_rel);
    assert_eq!(
        worker_status_codex_transcript_path_in(Some(&sessions), Some(clone), session_id),
        Some(first.clone())
    );

    let second = sessions.join("2026/07/28/rollout-second.jsonl");
    std::fs::write(
        &second,
        format!(
            r#"{{"type":"session_meta","payload":{{"cwd":"{clone}","originator":"codex-tui","source":"cli"}}}}"#
        ),
    )
    .unwrap();
    filetime::set_file_mtime(
        &first,
        filetime::FileTime::from_system_time(
            std::time::SystemTime::now() - std::time::Duration::from_secs(60),
        ),
    )
    .unwrap();

    let key = WorkerTranscriptCacheKey {
        cli: "codex",
        base_dirs: vec![sessions.clone()],
        clone_path: Some(clone.to_string()),
        session_id: session_id.to_string(),
    };
    worker_transcript_cache()
        .lock()
        .unwrap()
        .get_mut(&key)
        .expect("cache entry")
        .resolved_at = std::time::Instant::now() - WORKER_TRANSCRIPT_CACHE_TTL;

    assert_eq!(
        worker_status_codex_transcript_path_in(Some(&sessions), Some(clone), session_id),
        Some(second),
        "expired cache entries must discover a newer live rollout"
    );
}

#[test]
fn grok_worker_status_cache_amortizes_and_refreshes_after_ttl() {
    let session_id = "grok-cache-refresh-session";
    let clone = "/tmp/grok-cache-refresh";
    let (_tmp, sessions) = fake_grok_sessions_dir(&[("first-cwd", &[session_id])]);
    let first = sessions
        .join("first-cwd")
        .join(session_id)
        .join("updates.jsonl");
    let cold = worker_status_cached_transcript_resolution_in(
        Some(&sessions),
        Some(clone),
        session_id,
        cas_mux::SupervisorCli::Grok,
    );
    assert_eq!(cold, TranscriptResolution::Resolved(first.clone()));

    let key = WorkerTranscriptCacheKey {
        cli: "grok",
        base_dirs: vec![sessions.clone()],
        clone_path: Some(clone.to_string()),
        session_id: session_id.to_string(),
    };
    let cached_at = worker_transcript_cache()
        .lock()
        .unwrap()
        .get(&key)
        .expect("cold Grok lookup must populate cache")
        .resolved_at;

    std::fs::remove_file(&first).unwrap();
    let second_dir = sessions.join("second-cwd").join(session_id);
    std::fs::create_dir_all(&second_dir).unwrap();
    let second = second_dir.join("updates.jsonl");
    std::fs::write(&second, b"").unwrap();

    let warm = worker_status_cached_transcript_resolution_in(
        Some(&sessions),
        Some(clone),
        session_id,
        cas_mux::SupervisorCli::Grok,
    );
    assert_eq!(
        warm,
        TranscriptResolution::Resolved(first),
        "warm worker_status/activity polls must reuse the Grok resolution"
    );
    assert_eq!(
        worker_transcript_cache()
            .lock()
            .unwrap()
            .get(&key)
            .expect("warm Grok lookup must retain cache entry")
            .resolved_at,
        cached_at
    );

    worker_transcript_cache()
        .lock()
        .unwrap()
        .get_mut(&key)
        .expect("Grok cache entry")
        .resolved_at = std::time::Instant::now() - WORKER_TRANSCRIPT_CACHE_TTL;
    let refreshed = worker_status_cached_transcript_resolution_in(
        Some(&sessions),
        Some(clone),
        session_id,
        cas_mux::SupervisorCli::Grok,
    );
    assert_eq!(
        refreshed,
        TranscriptResolution::Resolved(second),
        "expired Grok cache entries must discover the moved transcript"
    );
}

#[test]
fn hard_dead_codex_status_surfaces_cached_synthesized_and_ambiguous_salvage() {
    let empty = tempfile::tempdir().unwrap();
    let session_id = "codex-hard-dead-synthesized";
    let clone = "/tmp/codex-hard-dead";
    let synthesized = WorkerStatusTranscriptResolution {
        resolution: worker_status_cached_transcript_resolution_in(
            Some(empty.path()),
            Some(clone),
            session_id,
            cas_mux::SupervisorCli::Codex,
        ),
        base_dir_resolved: true,
    };
    let synthesized_output = hard_dead_worker_transcript_block(
        Some(&synthesized),
        Some(clone),
        session_id,
        cas_mux::SupervisorCli::Codex,
    );
    assert!(synthesized_output.contains("Likely transcript:"));
    assert!(synthesized_output.contains(&format!("Session: {session_id}")));
    assert!(!synthesized_output.contains("unresolved Codex rollout"));

    let collision_id = "019f84af-3121-7950-ba14-b01db2dad6c7";
    let first_rel = format!("2026/07/28/rollout-first-{collision_id}.jsonl");
    let second_rel = format!("2026/07/29/rollout-second-{collision_id}.jsonl");
    let (_tmp, sessions) =
        fake_codex_sessions_dir(&[(&first_rel, clone), (&second_rel, clone)]);
    let ambiguous = WorkerStatusTranscriptResolution {
        resolution: worker_status_cached_transcript_resolution_in(
            Some(&sessions),
            Some(clone),
            collision_id,
            cas_mux::SupervisorCli::Codex,
        ),
        base_dir_resolved: true,
    };
    let ambiguous_output = hard_dead_worker_transcript_block(
        Some(&ambiguous),
        Some(clone),
        collision_id,
        cas_mux::SupervisorCli::Codex,
    );
    assert!(ambiguous_output.contains("Transcript candidates"));
    assert!(ambiguous_output.contains(&first_rel));
    assert!(ambiguous_output.contains(&second_rel));
    assert!(ambiguous_output.contains("Likely synthesized:"));
}

/// cas-ceeb, cas-b76b: a transcript over 256 KiB whose tail starts in the
/// middle of a UTF-8 character still reads. A Claude transcript ending in
/// the real "Login expired" refusal classifies as an account failure; a
/// Codex rollout ending in an out-of-credit turn classifies as limited.
#[test]
fn a_long_transcript_cut_mid_character_still_detects_the_logout() {
    const TAIL: usize = 256 * 1024;
    let dir = tempfile::tempdir().unwrap();
    // A '界' run whose 256 KiB tail starts one byte into a character.
    let long = |name: &str, record: &str| {
        let run = "界".repeat(100_000);
        let pad = (0..3)
            .find(|pad| (run.len() + pad + 1 + record.len() + 1 - TAIL) % 3 == 1)
            .unwrap();
        let body = format!("{run}{}\n{record}\n", "x".repeat(pad));
        assert!(!body.is_char_boundary(body.len() - TAIL), "the fixture must cut a character");
        let path = dir.path().join(name);
        std::fs::write(&path, body).unwrap();
        path
    };
    let claude = long(
        "session.jsonl",
        r#"{"type":"assistant","timestamp":"2026-10-20T16:42:04.720Z","message":{"model":"<synthetic>","role":"assistant","content":[{"type":"text","text":"Login expired · Please run /login"}]},"error":"authentication_failed","isApiErrorMessage":true}"#,
    );
    assert!(
        auth_failure_evidence_at(Some(&claude), cas_mux::SupervisorCli::Claude).failed(),
        "a logged-out supervisor with a long transcript must be detected"
    );
    let codex = long(
        "rollout.jsonl",
        r#"{"timestamp":"2026-10-20T19:00:00Z","type":"event_msg","payload":{"type":"task_complete","error":"You've hit your usage limit","rate_limits":{"credits":{"has_credits":false}}}}"#,
    );
    assert!(
        matches!(
            codex_rollout_usage_limit_evidence(Some(&codex), cas_mux::SupervisorCli::Codex),
            UsageLimitEvidence::Limited { .. }
        ),
        "an out-of-credit worker with a long rollout must be detected"
    );
}

#[test]
fn worker_cli_from_agent_parses_grok_metadata() {
    let mut agent = cas_types::Agent::new("sess-1".to_string(), "grok-worker".to_string());
    agent
        .metadata
        .insert("worker_cli".to_string(), "grok".to_string());
    assert_eq!(worker_cli_from_agent(&agent), cas_mux::SupervisorCli::Grok);
}

/// cas-033a AC3: each harness's worker recipe round-trips from the env
/// its own MCP server sees, through the registry row, into the recycle
/// spec, and the routing policy accepts it.
#[test]
fn worker_recipe_round_trips_for_every_harness_cas_033a() {
    use cas_mux::SupervisorCli;
    for cli in [
        SupervisorCli::Claude,
        SupervisorCli::Codex,
        SupervisorCli::Grok,
        SupervisorCli::OpenCode,
    ] {
        let model = cas_factory::default_worker_model_for_cli(cli);
        let effort = cas_factory::default_worker_effort_for_cli(cli);
        let account = format!("/accounts/{}", cli.backend().name());
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
            ("CAS_AGENT_ROLE", "worker"),
            ("CAS_FACTORY_WORKER_CLI", cli.backend().name()),
            ("CAS_FACTORY_WORKER_MODEL", model),
            ("CAS_FACTORY_WORKER_EFFORT", effort.as_str()),
            ("CAS_FACTORY_WORKER_ACCOUNT_DIR", &account),
        ]);
        let mut agent = cas_types::Agent::new("sess".into(), format!("{cli:?}-worker"));
        agent.role = cas_types::AgentRole::Worker;
        crate::mcp::daemon::apply_factory_worker_metadata(&mut agent, None);
        let spec = worker_spec_from_agent(&agent);
        assert_eq!(spec.cli, cli);
        assert_eq!(spec.model.as_deref(), Some(model), "{cli:?}");
        assert_eq!(spec.effort, Some(effort), "{cli:?}");
        assert_eq!(spec.config_dir.as_deref(), Some(account.as_str()), "{cli:?}");
        cas_factory::validate_explicit(&spec, &cas_factory::CapabilitySnapshot::default())
            .unwrap_or_else(|error| panic!("{cli:?} recipe must relaunch: {error}"));
    }
}

/// cas-033a AC1: a Claude worker whose row recorded the supervisor's
/// inherited default CLI (codex) next to its Claude model is recycled on
/// Claude, keeping its own model, effort and account.
#[test]
fn recycle_of_a_misrecorded_claude_worker_relaunches_on_claude_cas_033a() {
    let mut agent = cas_types::Agent::new("sess".into(), "clever-panther-60".into());
    for (key, value) in [
        ("worker_cli", "codex"),
        ("worker_model", "claude-opus-5-5"),
        ("worker_effort", "high"),
        ("worker_account_dir", "/home/u/.claude-support"),
    ] {
        agent.metadata.insert(key.into(), value.into());
    }
    let spec = worker_spec_from_agent(&agent);
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(spec.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(spec.effort, Some(cas_mux::Effort::High));
    assert_eq!(spec.config_dir.as_deref(), Some("/home/u/.claude-support"));
    cas_factory::validate_explicit(&spec, &cas_factory::CapabilitySnapshot::default())
        .expect("the repaired recipe relaunches");

    // A record that agrees with its model is kept as recorded.
    agent.metadata.insert("worker_cli".into(), "codex".into());
    agent.metadata.insert("worker_model".into(), "gpt-6-luna".into());
    assert_eq!(worker_spec_from_agent(&agent).cli, cas_mux::SupervisorCli::Codex);

    // cas-9153: a Codex worker whose row lost `worker_cli` (read as the
    // Claude fallback) still relaunches on Codex.
    agent.metadata.remove("worker_cli");
    agent.metadata.insert("worker_model".into(), "gpt-6.1-sol".into());
    let spec = worker_spec_from_agent(&agent);
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Codex);
    // cas-24f3: the Claude account came from the same foreign
    // registration; Codex has no hooks.json there, so the launch refused.
    assert_eq!(spec.config_dir, None, "a Codex relaunch must not use a Claude account");
    cas_factory::validate_explicit(&spec, &cas_factory::CapabilitySnapshot::default())
        .expect("the repaired Codex recipe relaunches");
}

/// cas-9153: a Codex worker spawned, then recycled twice, keeps its
/// harness, model and effort on its row each time, even when a process in
/// its pane (a hook or a `cas` command) re-registers the same session.
#[test]
fn codex_worker_recycled_twice_keeps_its_harness_model_and_effort_cas_9153() {
    let temp = tempfile::tempdir().unwrap();
    let store = crate::store::open_agent_store(temp.path()).unwrap();
    let mut spec = cas_mux::WorkerSpec {
        name: Some("happy-spider-16".into()),
        cli: cas_mux::SupervisorCli::Codex,
        model: Some("gpt-6.1-sol".into()),
        effort: Some(cas_mux::Effort::High),
        config_dir: None,
        requester_config_dir: None,
        requester_secure_storage_dir: None,
        ..Default::default()
    };
    for generation in 0..3 {
        let effort = spec.effort.map(|effort| effort.to_string());
        let pane = cas_pty::PtyConfig::codex(
            "happy-spider-16",
            "worker",
            temp.path().to_path_buf(),
            None,
            None,
            None,
            spec.model.as_deref(),
            effort.as_deref(),
            None,
        );
        let pane_value = |key: &str| {
            pane.env
                .iter()
                .rev()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
        };
        let session = pane_value("CAS_SESSION_ID").expect("pane session");
        let pane_cli = pane_value("CAS_FACTORY_WORKER_CLI");
        let pane_model = pane_value("CAS_FACTORY_WORKER_MODEL");
        let pane_effort = pane_value("CAS_FACTORY_WORKER_EFFORT");
        // The pane's own registration, then a bare `cas` re-registration.
        for vars in [
            vec![
                ("CAS_AGENT_ROLE", Some("worker")),
                ("CAS_FACTORY_WORKER_CLI", pane_cli.as_deref()),
                ("CAS_FACTORY_WORKER_MODEL", pane_model.as_deref()),
                ("CAS_FACTORY_WORKER_EFFORT", pane_effort.as_deref()),
                ("CAS_FACTORY_WORKER_ACCOUNT_DIR", None),
            ],
            vec![
                ("CAS_AGENT_ROLE", Some("worker")),
                ("CAS_FACTORY_WORKER_CLI", None),
                ("CAS_FACTORY_WORKER_MODEL", None),
                ("CAS_FACTORY_WORKER_EFFORT", None),
                ("CAS_FACTORY_WORKER_ACCOUNT_DIR", None),
            ],
        ] {
            let _env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&vars);
            let mut agent = cas_types::Agent::new(session.clone(), "happy-spider-16".into());
            agent.role = cas_types::AgentRole::Worker;
            crate::mcp::daemon::apply_factory_worker_metadata(&mut agent, None);
            crate::mcp::daemon::register_with_role_reconciliation(
                store.as_ref(),
                &agent,
                Some(cas_types::AgentRole::Worker),
            )
            .unwrap();
        }
        let row = store.get(&session).unwrap();
        assert_eq!(
            row.metadata.get("worker_cli").map(String::as_str),
            Some("codex"),
            "generation {generation}"
        );
        assert_eq!(
            row.metadata.get("worker_effort").map(String::as_str),
            Some("high"),
            "generation {generation}"
        );
        spec = worker_spec_from_agent(&row);
        assert_eq!(
            spec.cli,
            cas_mux::SupervisorCli::Codex,
            "generation {generation}"
        );
        assert_eq!(
            spec.model.as_deref(),
            Some("gpt-6.1-sol"),
            "generation {generation}"
        );
        assert_eq!(
            spec.effort,
            Some(cas_mux::Effort::High),
            "generation {generation}"
        );
        cas_factory::validate_explicit(&spec, &cas_factory::CapabilitySnapshot::default())
            .unwrap_or_else(|error| {
                panic!("generation {generation} recipe must relaunch: {error}")
            });
    }
}
#[test]
fn worker_cli_from_agent_defaults_to_claude_when_missing_or_invalid() {
    let agent = cas_types::Agent::new("sess-1".to_string(), "legacy-worker".to_string());
    assert_eq!(
        worker_cli_from_agent(&agent),
        cas_mux::SupervisorCli::Claude,
        "no worker_cli metadata (legacy agent) must default to Claude"
    );

    let mut bad_agent = cas_types::Agent::new("sess-2".to_string(), "bad-worker".to_string());
    bad_agent
        .metadata
        .insert("worker_cli".to_string(), "not-a-real-cli".to_string());
    assert_eq!(
        worker_cli_from_agent(&bad_agent),
        cas_mux::SupervisorCli::Claude,
        "an unparseable worker_cli value must default to Claude, not panic"
    );
}

#[test]
fn worker_status_reset_fallback_bounds_rollout_inventory_and_reads_recent_tails() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = env.home().join(".codex");
    let archive = root.join("sessions/2025/01/01");
    let recent = root.join("sessions/2026/10/27");
    std::fs::create_dir_all(&archive).unwrap();
    std::fs::create_dir_all(&recent).unwrap();
    let now = chrono::Utc::now();
    for i in 0..=STATUS_ROLLOUT_FILES {
        let path = recent.join(format!("rollout-{i:02}.jsonl"));
        let body = if i == 0 { serde_json::json!({"rate_limits": {
            "primary": {"window_minutes":300,"resets_at":now.timestamp()+3600},
            "secondary": {"window_minutes":10080,"resets_at":now.timestamp()+86400}
        }}).to_string() } else { "{}".into() };
        std::fs::write(&path, body).unwrap();
        std::fs::File::open(path).unwrap().set_times(std::fs::FileTimes::new()
            .set_modified(std::time::SystemTime::UNIX_EPOCH+std::time::Duration::from_secs(i as u64+10))).unwrap();
    }
    let prior_entries = status_codex_rollout_entries(&root).count();
    let archive_budget = STATUS_ROLLOUT_ENTRIES.saturating_sub(prior_entries);
    assert!(archive_budget > 1 && archive_budget < 300, "fixture cap must split the 300-file day");
    for i in 0..300 {
        let path = archive.join(format!("rollout-{i:03}.jsonl"));
        std::fs::write(&path, "{}\n").unwrap();
        std::fs::File::open(path).unwrap().set_times(std::fs::FileTimes::new()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)).unwrap();
    }
    let old_sample = std::fs::read_dir(&archive).unwrap().take(archive_budget)
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let newest_candidates = (0..300).rev().take(archive_budget)
        .map(|i| format!("rollout-{i:03}.jsonl"))
        .filter(|name| name != "rollout-299.jsonl")
        .collect::<Vec<_>>();
    let skipped_newest = newest_candidates.iter()
        .find(|name| !old_sample.contains(*name))
        // Some filesystems already enumerate this prefix newest-first.
        // Keep that valid layout as a control instead of panicking.
        .or_else(|| newest_candidates.iter().find(|name| old_sample.contains(*name)))
        .expect("fixture must contain a newest-name candidate")
        .clone();
    let newest_path = archive.join(&skipped_newest);
    std::fs::write(&newest_path, serde_json::json!({"rate_limits": {
        "primary": {"window_minutes":300,"resets_at":now.timestamp()+3600},
        "secondary": {"window_minutes":10080,"resets_at":now.timestamp()+86400}
    }}).to_string()).unwrap();
    std::fs::File::open(newest_path).unwrap().set_times(std::fs::FileTimes::new()
        .set_modified(std::time::SystemTime::UNIX_EPOCH+std::time::Duration::from_secs(31))).unwrap();
    let newest_named_path = archive.join("rollout-299.jsonl");
    std::fs::write(&newest_named_path, serde_json::json!({"rate_limits": {
        "primary": {"window_minutes":300,"resets_at":now.timestamp()+7200},
        "secondary": {"window_minutes":10080,"resets_at":now.timestamp()+172800}
    }}).to_string()).unwrap();
    std::fs::File::open(newest_named_path).unwrap().set_times(std::fs::FileTimes::new()
        .set_modified(std::time::SystemTime::UNIX_EPOCH+std::time::Duration::from_secs(30))).unwrap();
    let inspected = status_codex_rollout_entries(&root).count();
    assert!(inspected <= STATUS_ROLLOUT_ENTRIES, "status scanned {inspected} entries");
    let mut agent = cas_types::Agent::new("bounded-reset".into(), "worker".into());
    agent.metadata.insert("worker_cli".into(), "codex".into());
    agent.metadata.insert("worker_account_dir".into(), root.to_string_lossy().into_owned());
    let newest = worker_usage_reset_lines(&agent, None, now);
    let expected_reset = crate::account_registry::usage::format_reset(Some(now + chrono::Duration::hours(1)), now);
    assert!(newest.contains(&format!("5h: {expected_reset}")) && newest.contains("weekly: resets "),
        "newest rollout name in a 300-file day folder must survive the inventory cap: {newest}");
    std::fs::remove_file(archive.join(&skipped_newest)).unwrap();
    let newest_named = worker_usage_reset_lines(&agent, None, now);
    let expected_named_reset = crate::account_registry::usage::format_reset(Some(now + chrono::Duration::hours(2)), now);
    assert!(newest_named.contains(&format!("5h: {expected_named_reset}")),
        "the newest filename must remain in the capped sample: {newest_named}");
    std::fs::remove_file(archive.join("rollout-299.jsonl")).unwrap();
    let unknown = worker_usage_reset_lines(&agent, None, now);
    assert!(!unknown.contains("resets "), "an older file outside the newest 8 by mtime must stay unknown: {unknown}");
    std::fs::remove_file(recent.join(format!("rollout-{:02}.jsonl", STATUS_ROLLOUT_FILES))).unwrap();
    let known = worker_usage_reset_lines(&agent, None, now);
    assert!(known.contains("5h: resets ") && known.contains("weekly: resets "), "{known}");
}

#[test]
fn glob_candidates_returns_empty_on_missing_projects_dir() {
    // Glob on a nonexistent path must not panic — just return empty.
    let missing = std::path::Path::new("/tmp/does-not-exist-cas-900b");
    let (got, truncated) = glob_transcript_candidates(missing, TEST_SESSION);
    assert!(got.is_empty());
    assert!(!truncated);
}

#[test]
fn glob_candidates_escapes_session_id_metachars() {
    // cas-900b adversarial P1: a rogue session_id containing glob
    // metacharacters (`*`, `?`, `[`) must not broaden the match and
    // surface unrelated transcripts. We create a "real" file at
    // `*.jsonl` (by using a sentinel session_id for the fake dir)
    // plus noise files, and glob for the literal `*` session id;
    // only a file whose stem is literally `*` should come back, and
    // in this layout there is none, so the result is empty.
    let (_tmp, projects) = fake_projects_dir(&[
        ("-home-alice-one", &[TEST_SESSION, "another-session"]),
        ("-home-alice-two", &["yet-another"]),
    ]);
    // A malicious session_id: `*` would, if unescaped, match every
    // .jsonl under every project dir. With the fix, glob::Pattern::escape
    // turns it into `[*]` (glob literal) so it only matches a file
    // literally named `*.jsonl` — which doesn't exist here.
    let (got, _) = glob_transcript_candidates(&projects, "*");
    assert!(
        got.is_empty(),
        "escaped `*` must not match arbitrary .jsonl files; got {got:?}"
    );
}

#[test]
fn glob_candidates_truncates_at_max() {
    // cas-900b adversarial P1: bound latency under high-cardinality
    // layouts. Build a layout with MAX+5 matches and confirm the
    // truncated flag fires and the vec length stops at MAX.
    let tmp = tempfile::tempdir().unwrap();
    let projects = tmp.path().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    for i in 0..(MAX_TRANSCRIPT_CANDIDATES + 5) {
        let d = projects.join(format!("proj-{i}"));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(format!("{TEST_SESSION}.jsonl")), b"").unwrap();
    }
    let (got, truncated) = glob_transcript_candidates(&projects, TEST_SESSION);
    assert_eq!(got.len(), MAX_TRANSCRIPT_CANDIDATES);
    assert!(truncated, "MAX+5 inputs must trip the truncated flag");
}

#[test]
fn render_transcript_block_resolved_contains_session_and_path() {
    let path = std::path::PathBuf::from("/home/u/.claude/projects/x/ses.jsonl");
    let got = render_transcript_block(
        &TranscriptResolution::Resolved(path.clone()),
        TEST_SESSION,
        true,
    );
    assert!(got.contains("Transcript: /home/u/.claude/projects/x/ses.jsonl"));
    assert!(got.contains(&format!("Session: {TEST_SESSION}")));
    assert!(!got.contains("Likely"));
}

#[test]
fn render_transcript_block_synthesized_labels_likely_and_surfaces_session() {
    let synth = "~/.claude/projects/-home-x/ses.jsonl".to_string();
    let got = render_transcript_block(
        &TranscriptResolution::Synthesized(synth.clone()),
        TEST_SESSION,
        true,
    );
    assert!(got.contains(&format!("Likely transcript: {synth}")));
    assert!(got.contains(&format!("Session: {TEST_SESSION}")));
}

#[test]
fn render_transcript_block_synthesized_no_home_notes_skipped_glob() {
    // cas-900b adversarial P3: distinguish home-dir failure from
    // clone-path failure.
    let synth = synthesized_unknown_clone_path(TEST_SESSION);
    let got = render_transcript_block(
        &TranscriptResolution::Synthesized(synth),
        TEST_SESSION,
        false,
    );
    assert!(got.contains("home dir unresolvable"));
    assert!(got.contains("glob skipped"));
}

#[test]
fn render_transcript_block_ambiguous_lists_candidates_with_session_and_fallback() {
    let matches = vec![
        std::path::PathBuf::from("/p/a/ses.jsonl"),
        std::path::PathBuf::from("/p/b/ses.jsonl"),
    ];
    let synthesized = "~/.claude/projects/-p-a/ses.jsonl".to_string();
    let got = render_transcript_block(
        &TranscriptResolution::Ambiguous {
            matches,
            synthesized: synthesized.clone(),
            truncated: false,
        },
        TEST_SESSION,
        true,
    );
    assert!(got.contains(&format!("candidates (session {TEST_SESSION})")));
    assert!(got.contains("- /p/a/ses.jsonl"));
    assert!(got.contains("- /p/b/ses.jsonl"));
    assert!(got.contains(&format!("Likely synthesized: {synthesized}")));
    assert!(!got.contains("truncated"));
}

#[test]
fn render_transcript_block_ambiguous_truncated_notes_cap() {
    let got = render_transcript_block(
        &TranscriptResolution::Ambiguous {
            matches: vec![std::path::PathBuf::from("/p/a/ses.jsonl")],
            synthesized: "<s>".to_string(),
            truncated: true,
        },
        TEST_SESSION,
        true,
    );
    assert!(got.contains("truncated"));
    assert!(got.contains(&format!("{MAX_TRANSCRIPT_CANDIDATES}")));
}
