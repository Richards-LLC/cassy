#[cfg(target_os = "linux")]
use crate::ui::factory::{
    gui_socket_path, metadata_path, session_fixtures::{recorded_session, stale_socket}, socket_path,
};

#[cfg(target_os = "linux")]
#[test]
fn kill_stale_session_removes_gui_socket_cas_c636() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    recorded_session("killed", i32::MAX as u32);
    stale_socket(&socket_path("killed"));
    stale_socket(&gui_socket_path("killed"));
    assert_eq!(
        crate::cli::factory::end_session_by_name("killed").unwrap(),
        crate::cli::factory::EndSessionOutcome::CleanedStale
    );
    assert!(!socket_path("killed").exists());
    assert!(!gui_socket_path("killed").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn kill_waits_for_exit_and_removes_both_sockets_cas_c636() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut child = crate::bounded_process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    recorded_session("terminating", child.id());
    stale_socket(&socket_path("terminating"));
    stale_socket(&gui_socket_path("terminating"));
    let outcome = crate::cli::factory::end_session_by_name("terminating");
    // Always reap our child, even if the assertion fails.
    let _ = child.kill();
    child.wait().unwrap();
    assert_eq!(
        outcome.unwrap(),
        crate::cli::factory::EndSessionOutcome::Ended
    );
    assert!(!metadata_path("terminating").exists());
    assert!(!socket_path("terminating").exists());
    assert!(!gui_socket_path("terminating").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn reused_pid_never_signalled_or_unlinked_cas_c636() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let manager = recorded_session("recycled", std::process::id());
    let mut metadata = manager
        .find_session(Some("recycled"))
        .unwrap()
        .unwrap()
        .metadata;
    metadata.daemon_pid_starttime = Some(metadata.daemon_pid_starttime.unwrap() + 1);
    manager.save_metadata(&metadata).unwrap();
    stale_socket(&socket_path("recycled"));
    stale_socket(&gui_socket_path("recycled"));
    assert_eq!(
        manager
            .find_session(Some("recycled"))
            .unwrap()
            .unwrap()
            .status_label(),
        "dead"
    );
    assert_eq!(
        crate::cli::factory::end_session_by_name("recycled").unwrap(),
        crate::cli::factory::EndSessionOutcome::CleanedStale
    );
    assert!(socket_path("recycled").exists());
    assert!(gui_socket_path("recycled").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn cli_kill_cleans_main_and_gui_cas_c636() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    recorded_session("cli-dead", i32::MAX as u32);
    stale_socket(&socket_path("cli-dead"));
    stale_socket(&gui_socket_path("cli-dead"));
    crate::cli::factory::execute_kill(Some("cli-dead"), true, false).unwrap();
    assert!(!metadata_path("cli-dead").exists());
    assert!(!socket_path("cli-dead").exists());
    assert!(!gui_socket_path("cli-dead").exists());
}
