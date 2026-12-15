//! Hook tests from `crates/cas-hooks/src/handlers/session_hygiene.rs` that need the `cas` application.

use std::fs;

use crate::hooks::handlers::session_hygiene::build_session_start_orphan_banner;
use crate::test_env_guard::TestEnvGuard;
use crate::hooks::handlers::session_hygiene::*;

/// cas-b7dd (GH #88): a session starting with a leftover registration from
/// a dead session must be told, with the port named and an adopt-or-kill
/// instruction — the alternative is inheriting it silently and meeting it
/// as EADDRINUSE later.
#[test]
fn orphan_banner_names_dead_session_leftovers_and_never_kills() {
    use cas_runtime::process_liveness::pid_alive;

    let _env = TestEnvGuard::temp_home();

    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    fs::create_dir_all(&cas_root).unwrap();

    // A registration owned by a session that is not running, whose process
    // is this test process (so it reads as genuinely live).
    let self_pid = std::process::id();
    let id = "srv-banner";
    super::fixtures::register_orphan_server(
        &cas_root,
        id,
        "vite",
        self_pid,
        5173,
        "session-that-died",
    )
    .unwrap();

    let banner = build_session_start_orphan_banner(&cas_root)
        .expect("leftover from a dead session must be surfaced");
    assert!(banner.contains("vite"), "banner: {banner}");
    assert!(banner.contains("session-that-died"), "banner: {banner}");
    assert!(banner.contains("Adopt or kill"), "banner: {banner}");
    assert!(
        banner.contains("gc_cleanup"),
        "the banner must name the reclaim command: {banner}"
    );

    // Visibility only: the banner must not have signalled anything.
    assert!(pid_alive(self_pid), "building a banner must never kill");
    assert!(
        super::fixtures::server_is_registered(&cas_root, id).unwrap(),
        "and must never clear records"
    );
}

#[test]
fn orphan_banner_is_silent_when_there_is_nothing_to_report() {
    let _env = super::fixtures::home_env();
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    fs::create_dir_all(&cas_root).unwrap();
    assert!(
        build_session_start_orphan_banner(&cas_root).is_none(),
        "no leftovers must mean no banner — this fires on every session start"
    );
}
