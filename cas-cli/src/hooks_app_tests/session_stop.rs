//! Hook tests from `crates/cas-hooks/src/handlers/handlers_middle/session_stop/mod.rs` that need the `cas` application.

use crate::hooks::handlers::handlers_middle::emit_worker_final_git_state;
use cas_store::{EventStore, SqliteEventStore};
use cas_types::EventType;
use crate::bounded_process::Command;
use tempfile::TempDir;

fn setup_git_repo_with_factory_branch(tmp: &std::path::Path) {
    Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(tmp)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.email", "test@cas"])
        .current_dir(tmp)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Cassy Test"])
        .current_dir(tmp)
        .output()
        .unwrap();
    std::fs::write(tmp.join("README"), "init").unwrap();
    Command::new("git")
        .args(["add", "README"])
        .current_dir(tmp)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(tmp)
        .output()
        .unwrap();
    Command::new("git")
        .args(["checkout", "-b", "factory/stop-worker"])
        .current_dir(tmp)
        .output()
        .unwrap();
    std::fs::write(tmp.join("work.rs"), "// task").unwrap();
    Command::new("git")
        .args(["add", "work.rs"])
        .current_dir(tmp)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "feat: worker task done"])
        .current_dir(tmp)
        .output()
        .unwrap();
}

/// cas-86c5: per-turn git-state snapshots must use "checkpoint" not
/// "session-stop" in their activity-feed summary. "session-stop" implied
/// the worker died; supervisors were resetting tasks on alive workers as a
/// result. This test is a mutation guard — if the format! call reverts to
/// "session-stop", it fails here before any supervisor sees the misleading text.
#[test]
fn git_state_summary_uses_checkpoint_not_session_stop() {
    let _env = super::fixtures::home_env();
    let git_dir = TempDir::new().expect("git tempdir");
    setup_git_repo_with_factory_branch(git_dir.path());

    let cas_dir = TempDir::new().expect("cas tempdir");

    emit_worker_final_git_state(
        cas_dir.path(),
        "guard-worker",
        git_dir.path(),
        "ses-86c5-label-guard",
    );

    let store = SqliteEventStore::open(cas_dir.path()).expect("event store must open");
    let events = store.list_recent(5).expect("list_recent must succeed");

    assert!(!events.is_empty(), "must write at least one event");
    let summary = &events[0].summary;

    assert!(
        !summary.starts_with("session-stop"),
        "summary must NOT start with 'session-stop' — use 'checkpoint' instead \
         (cas-86c5: misleading label causes supervisors to reset alive workers). \
         Got: {summary}"
    );
    assert!(
        summary.starts_with("checkpoint"),
        "summary must start with 'checkpoint'. Got: {summary}"
    );
    assert!(
        summary.contains("PR: unknown (branch not on origin locally)"),
        "a missing local remote ref must remain distinguishable from no PR: {summary}"
    );
}

/// AC1 + AC4 (cas-5c0a): emit_worker_final_git_state writes a WorkerGitCommit
/// event to the event store carrying the worker's branch and session ID.
///
/// FAILS with the stub (stub does nothing; store has 0 events).
/// PASSES once the real implementation calls the event store.
#[test]
fn emit_final_git_state_writes_worker_git_commit_event() {
    let _env = super::fixtures::home_env();
    let git_dir = TempDir::new().expect("git tempdir");
    setup_git_repo_with_factory_branch(git_dir.path());

    let cas_dir = TempDir::new().expect("cas tempdir");

    emit_worker_final_git_state(
        cas_dir.path(),
        "stop-worker",
        git_dir.path(),
        "ses-b3-test-001",
    );

    let store = SqliteEventStore::open(cas_dir.path()).expect("event store must open");
    let events = store.list_recent(10).expect("list_recent must succeed");

    assert!(
        !events.is_empty(),
        "emit must write at least one event; got 0 — stub was not replaced"
    );

    let evt = &events[0];
    assert_eq!(
        evt.event_type,
        EventType::WorkerGitCommit,
        "event_type must be WorkerGitCommit; got {:?}",
        evt.event_type
    );
    assert_eq!(
        evt.entity_id, "stop-worker",
        "entity_id must be the worker name"
    );
    assert!(
        evt.summary.contains("factory/stop-worker"),
        "summary must include branch name: {}",
        evt.summary
    );
    assert_eq!(
        evt.session_id.as_deref(),
        Some("ses-b3-test-001"),
        "session_id must be set on the event"
    );
}
