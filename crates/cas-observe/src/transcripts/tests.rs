use super::super::test_support::{fake_codex_sessions_dir, fake_codex_sessions_dir_with_metadata};
use super::*;
use cas_types::AgentRole;

/// Session id used across the glob tests. Stable UUID shape, unique
/// across fake projects so the glob doesn't collide with anything else
/// the test happens to create.
const TEST_SESSION: &str = "cas-900b-test-0000-0000-000000000000";

/// `<project>/.cas/worktrees/<worker>` for each worker.
fn setup_factory_project_with_worker_worktrees(
    workers: &[&str],
) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let project = tmp.path().join("project");
    for worker in workers {
        std::fs::create_dir_all(project.join(".cas/worktrees").join(worker)).unwrap();
    }
    (tmp, project)
}

/// Create a fake `~/.claude/projects/` layout in a tempdir and return
/// the `projects` subdir path. `projects` is populated with `dirs`
/// entries, each containing a `<session_id>.jsonl` for sessions in
/// that dir's `contains_sessions` list.
fn fake_projects_dir(dirs: &[(&str, &[&str])]) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let projects = tmp.path().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    for (dir_name, sessions) in dirs {
        let d = projects.join(dir_name);
        std::fs::create_dir_all(&d).unwrap();
        for s in *sessions {
            std::fs::write(d.join(format!("{s}.jsonl")), b"").unwrap();
        }
    }
    (tmp, projects)
}

/// Build `<tmp>/sessions/<cwd-dir-name>/<session-uuid>/{updates.jsonl,
/// chat_history.jsonl, signals.json}` — Grok's directory-per-session
/// layout, structurally different from `fake_projects_dir`'s flat
/// `<dir>/<session>.jsonl`. `cwd_dir_name` is whatever the caller wants
/// on disk (tests pin exact encoding separately); `sessions` is a list
/// of session-uuid directories to create under it, each populated with
/// all three Grok files (empty).
fn fake_grok_sessions_dir(dirs: &[(&str, &[&str])]) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    for (cwd_dir_name, session_uuids) in dirs {
        let cwd_dir = sessions.join(cwd_dir_name);
        for uuid in *session_uuids {
            let session_dir = cwd_dir.join(uuid);
            std::fs::create_dir_all(&session_dir).unwrap();
            std::fs::write(session_dir.join("updates.jsonl"), b"").unwrap();
            std::fs::write(session_dir.join("chat_history.jsonl"), b"").unwrap();
            std::fs::write(session_dir.join("signals.json"), b"{}").unwrap();
        }
    }
    (tmp, sessions)
}

#[test]
fn resolve_grok_transcript_returns_resolved_on_unique_match() {
    let session = "grok-session-0000-0000-000000000000";
    let (_tmp, sessions) =
        fake_grok_sessions_dir(&[("%2Fhome%2Falice%2Fworkspace", &[session])]);
    let got = resolve_transcript(
        Some(&sessions),
        Some("/home/alice/workspace"),
        session,
        cas_mux::SupervisorCli::Grok,
    );
    let expected_path = sessions
        .join("%2Fhome%2Falice%2Fworkspace")
        .join(session)
        .join("updates.jsonl");
    assert_eq!(got, TranscriptResolution::Resolved(expected_path));
}

#[test]
fn resolve_codex_transcript_matches_by_cwd() {
    let clone = "/home/pippenz/Petrastella/ozer/.cas/worktrees/worker-android";
    let rel =
        "2026/07/21/rollout-2026-07-21T08-38-21-019f84af-3121-7950-ba14-b01db2dad6c7.jsonl";
    let (_tmp, sessions) = fake_codex_sessions_dir(&[(rel, clone)]);
    // Cassy session id is NOT the rollout UUID — resolution must use cwd.
    let cas_session = "codex-worker-android-2f828ac6-deadbeefcafe";
    let got = resolve_transcript(
        Some(&sessions),
        Some(clone),
        cas_session,
        cas_mux::SupervisorCli::Codex,
    );
    let expected = sessions.join(rel);
    assert_eq!(got, TranscriptResolution::Resolved(expected));
}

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

/// The stalled alert asks `resolve_worker` for a transcript and stays silent
/// without one, so an OpenCode worker never raised it.
#[test]
fn an_opencode_workers_transcript_reaches_the_stalled_alert_and_delivery() {
    let project = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let mut agent = cas_types::Agent::new_with_role(
        "opencode-one".into(), "one".into(), cas_types::AgentRole::Worker,
    );
    agent.metadata.insert("worker_cli".into(), "opencode".into());
    crate::store::open_agent_store(&root).unwrap().register(&agent).unwrap();
    let path = cas_mux::opencode_session_transcript_path(&root, &agent.id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "").unwrap();
    assert_eq!(crate::workers::resolve_worker(&root, "one").unwrap().transcript_path, Some(path.clone()));
    assert_eq!(worker_transcript_path_for_agent(&root, &agent), Some(path));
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
fn synthesized_path_matches_claude_code_escape() {
    // Observed in the field (crisp-badger-65): keep this pinned as the
    // fallback contract for Synthesized / Ambiguous branches.
    let clone = "/home/pippenz/Petrastella/cas-src/.cas/worktrees/crisp-badger-65";
    let session = "064e7b23-331d-4dae-9c6a-721cbbe9c024";
    let got = synthesized_transcript_path(clone, session);
    assert_eq!(
        got,
        "~/.claude/projects/-home-pippenz-Petrastella-cas-src--cas-worktrees-crisp-badger-65/\
             064e7b23-331d-4dae-9c6a-721cbbe9c024.jsonl"
    );
}

/// GH #2343, observed on disk: Claude stores `petra_stella_tools` as
/// `petra-stella-tools`. Keeping the underscore named a folder that does
/// not exist, so the worker's transcript never resolved.
#[test]
fn synthesized_path_replaces_every_non_alphanumeric_character() {
    let got = synthesized_transcript_path("/tmp/my_proj.sub dir", "abc");
    assert_eq!(got, "~/.claude/projects/-tmp-my-proj-sub-dir/abc.jsonl");
}

#[test]
fn codex_usage_limit_requires_the_latest_terminal_rollout_outcome() {
    let rollout = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        rollout.path(),
        concat!(
            r#"{"timestamp":"2026-08-20T12:00:00Z","type":"event_msg","payload":{"type":"task_complete","error":"You've hit your usage limit","rate_limits":{"credits":{"has_credits":false}}}}"#,
            "\n",
            r#"{"timestamp":"2026-08-20T12:01:00Z","type":"event_msg","payload":{"type":"task_complete"}}"#,
        ),
    )
    .unwrap();
    assert_eq!(
        codex_rollout_usage_limit_evidence(Some(rollout.path()), cas_mux::SupervisorCli::Codex),
        UsageLimitEvidence::Recovered,
        "a later successful terminal turn clears historical rollout text"
    );

    std::fs::write(
        rollout.path(),
        r#"{"timestamp":"2026-08-20T12:02:00Z","type":"event_msg","payload":{"type":"task_complete","error":"You've hit your usage limit","rate_limits":{"credits":{"has_credits":false}}}}"#,
    )
    .unwrap();
    assert_eq!(
        codex_rollout_usage_limit_evidence(Some(rollout.path()), cas_mux::SupervisorCli::Codex),
        UsageLimitEvidence::Limited {
            first_evidence: "2026-08-20T12:02:00Z".to_string(),
        }
    );
}

#[test]
fn claude_usage_limit_uses_first_refusal_until_a_real_answer() {
    let transcript = tempfile::NamedTempFile::new().unwrap();
    let refusal = r#"{"type":"assistant","isApiErrorMessage":true,"error":"rate_limit","timestamp":"2026-10-27T12:00:00Z","message":{"content":[{"type":"text","text":"You've hit your limit · resets 5pm"}]}}"#;
    let repeat = refusal.replace("12:00:00", "12:01:00");
    std::fs::write(transcript.path(), format!("{refusal}\n{repeat}\n")).unwrap();
    assert_eq!(codex_rollout_usage_limit_evidence(Some(transcript.path()), cas_mux::SupervisorCli::Claude),
        UsageLimitEvidence::Limited { first_evidence: "2026-10-27T12:00:00Z".into() });
    std::fs::write(transcript.path(), format!("{refusal}\n{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Continuing the task\"}}]}}}}\n")).unwrap();
    assert_eq!(codex_rollout_usage_limit_evidence(Some(transcript.path()), cas_mux::SupervisorCli::Claude), UsageLimitEvidence::Recovered);
    // Quoting a limit in user input is not terminal harness evidence.
    std::fs::write(transcript.path(), r#"{"type":"user","message":{"content":"You've hit your limit"}}"#).unwrap();
    assert_eq!(codex_rollout_usage_limit_evidence(Some(transcript.path()), cas_mux::SupervisorCli::Claude), UsageLimitEvidence::Recovered);
}

/// agy mints its own conversation id: the Cassy session names no file until
/// the hooks record which conversation it runs, and then every consumer of
/// the shared resolver (worker_status, the wake gate, is-wedged) gets the
/// real log (cas-d200).
#[test]
fn agy_transcript_resolves_through_the_recorded_conversation() {
    let agy = cas_mux::SupervisorCli::Agy;
    let state = tempfile::tempdir().unwrap();
    let resolve =
        || resolve_worker_transcript_path_in(Some(state.path()), None, "cas-session", agy);
    assert_eq!(resolve(), None);

    let logs = state.path().join("brain/conv-1/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("transcript.jsonl"), "{}\n").unwrap();
    cas_pty::record_agy_conversation_in(state.path(), "cas-session", "conv-1").unwrap();
    assert_eq!(
        resolve(),
        Some(std::fs::canonicalize(logs.join("transcript.jsonl")).unwrap())
    );
}

#[test]
fn resolve_worker_clone_path_uses_convention_when_metadata_absent_and_worktree_exists() {
    let (_tmp, project) = setup_factory_project_with_worker_worktrees(&["recipes-fixer"]);
    let cas_root = project.join(".cas");
    let expected = cas_root.join("worktrees/recipes-fixer");
    let agent = cas_types::Agent::new_with_role(
        "session-1".to_string(),
        "recipes-fixer".to_string(),
        AgentRole::Worker,
    );
    // No clone_path metadata — the post-spawn race in the bug report.
    assert!(!agent.metadata.contains_key("clone_path"));

    match resolve_worker_clone_path(&cas_root, &agent) {
        WorkerClonePathResolve::Ready(path) => {
            assert_eq!(path, expected);
        }
        other => panic!("expected Ready(convention path), got {other:?}"),
    }
}

#[test]
fn resolve_worker_clone_path_prefers_existing_metadata_over_convention() {
    let (_tmp, project) = setup_factory_project_with_worker_worktrees(&["named-a", "named-b"]);
    let cas_root = project.join(".cas");
    let meta_path = cas_root.join("worktrees/named-b");
    let mut agent = cas_types::Agent::new_with_role(
        "session-1".to_string(),
        "named-a".to_string(),
        AgentRole::Worker,
    );
    agent.metadata.insert(
        "clone_path".to_string(),
        meta_path.to_string_lossy().to_string(),
    );

    match resolve_worker_clone_path(&cas_root, &agent) {
        WorkerClonePathResolve::Ready(path) => assert_eq!(path, meta_path),
        other => panic!("expected Ready(metadata path), got {other:?}"),
    }
}

#[test]
fn resolve_worker_clone_path_not_on_disk_when_neither_exists() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let cas_root = tmp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let agent = cas_types::Agent::new_with_role(
        "session-1".to_string(),
        "ghost-worker".to_string(),
        AgentRole::Worker,
    );

    match resolve_worker_clone_path(&cas_root, &agent) {
        WorkerClonePathResolve::NotOnDisk {
            candidate,
            had_metadata,
        } => {
            assert!(!had_metadata);
            assert_eq!(candidate, cas_root.join("worktrees/ghost-worker"));
        }
        other => panic!("expected NotOnDisk, got {other:?}"),
    }
}
