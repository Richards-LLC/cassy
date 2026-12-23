// Drives `cas_factory_runtime::factory::daemon::runtime::queue_and_events::stall_nudge_rework_tests` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::queue_and_events::stall_nudge_rework_tests::*;
use crate::ui::factory::daemon::runtime::queue_and_events::*;
use crate::bounded_process::Command;
use crate::store::{AgentStore, TaskStore, open_prompt_queue_store};
use crate::ui::factory::daemon::FactoryDaemon;
use crate::ui::factory::daemon::runtime::queue_and_events::subdir_test_hooks::subdir_hooks;
use std::io::{Read, Write};
use std::time::Duration;

/// A ready Codex worker whose process keeps every byte typed into it at `input`.
async fn make_recording_worker_ready(daemon: &mut FactoryDaemon, input: &std::path::Path) {
    let args = vec!["-c".into(), "stty raw -echo; printf ready; exec cat > \"$1\"".into(), "sh".into(), input.to_string_lossy().into_owned()];
    make_worker_ready_with(daemon, cas_mux::SupervisorCli::Codex, args).await;
}

/// GH #2128: a Codex worker's assignment wake must not go out while its Cassy MCP
/// server has not listed its tools; it goes out once the server reports it did.
#[tokio::test]
async fn a_codex_workers_first_wake_waits_for_its_cassy_tools_gh_2128() {
    let (root, cas_dir, _worker, _nudge) = fixture(false);
    let mut daemon = crate::ui::factory::daemon::runtime::provisioning_tests::daemon(&cas_dir);
    let typed = root.path().join("worker-input");
    make_recording_worker_ready(&mut daemon, &typed).await;
    crate::factory_tools_ready::await_listing(&cas_dir, &daemon.session_name, "worker-a");
    let queue = open_prompt_queue_store(&cas_dir).unwrap();
    let wake = queue.enqueue("supervisor", "worker-a", "your next instruction").unwrap();

    // A ready pane takes a queued wake within a pass or two; several passes show it is held.
    for _ in 0..4 {
        daemon.process_prompt_queue().await.unwrap();
        crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::settle_injected_writes(&mut daemon).await;
    }
    assert!(queue.queued_prompt(wake).unwrap().unwrap().processed_at.is_none(), "no wake before the tools are listed");
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    let reason: Option<String> = conn.query_row("SELECT last_pending_reason FROM prompt_queue WHERE id = ?", [wake], |r| r.get(0)).unwrap();
    assert_eq!(reason.as_deref(), Some("gated_not_ready"));

    // The front lists tools privately before Codex has any: that does not release the wake.
    let mut env = crate::test_env_guard::TestEnvGuard::with_vars(&[
        ("CAS_AGENT_ROLE", "worker"),
        ("CAS_FACTORY_SESSION", daemon.session_name.as_str()),
        ("CAS_AGENT_NAME", "worker-a"),
    ]);
    crate::factory_tools_ready::note_tools_listed(&cas_dir, &format!("{}probe", crate::factory_tools_ready::FRONT_PROBE_PREFIX));
    for _ in 0..4 {
        daemon.process_prompt_queue().await.unwrap();
        crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::settle_injected_writes(&mut daemon).await;
    }
    assert!(queue.queued_prompt(wake).unwrap().unwrap().processed_at.is_none(), "a private probe listing does not release the wake");

    // The external client's own tools/list does.
    crate::factory_tools_ready::note_tools_listed(&cas_dir, "1");
    for _ in 0..4 {
        daemon.process_prompt_queue().await.unwrap();
        crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::settle_injected_writes(&mut daemon).await;
    }
    assert!(queue.queued_prompt(wake).unwrap().unwrap().processed_at.is_some(), "the wake goes out once the tools are listed");

    // A hot update retires the backend that listed the tools, behind the same front,
    // and the client never lists again: the record names the front, so wakes still go.
    let retired_backend = {
        let mut child = crate::bounded_process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        child.id()
    };
    crate::factory_tools_ready::await_listing(&cas_dir, &daemon.session_name, "worker-a");
    env.set(crate::factory_tools_ready::FRONT_PID_ENV, &std::process::id().to_string());
    crate::factory_tools_ready::note_listed_by_backend_for_test(&cas_dir, "1", retired_backend);
    let after_swap = queue.enqueue("supervisor", "worker-a", "after the swap").unwrap();
    for _ in 0..4 {
        daemon.process_prompt_queue().await.unwrap();
        crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::settle_injected_writes(&mut daemon).await;
    }
    assert!(queue.queued_prompt(after_swap).unwrap().unwrap().processed_at.is_some(), "a backend swap does not hold the worker's wakes");

    // GH #2185: an upgraded daemon adopts an idle Codex worker whose server listed its
    // tools before any record existed and never lists again. Its message is typed in,
    // and the worker's turn-start hook reads the turn that payload submitted.
    std::fs::remove_file(crate::factory_tools_ready::path_for_test(&cas_dir, &daemon.session_name, "worker-a")).unwrap();
    let body = "after the upgrade";
    let adopted = queue.enqueue("supervisor", "worker-a", body).unwrap();
    let mut turn = None;
    for _ in 0..20 {
        daemon.process_prompt_queue().await.unwrap();
        crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::settle_injected_writes(&mut daemon).await;
        turn = std::fs::read_to_string(&typed).unwrap().split('\r').find(|turn| turn.contains(body)).map(str::to_string);
        if turn.is_some() { break; }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let turn = turn.expect("the adopted worker's message is typed into its pane and submitted");
    let hook = cas_core::hooks::types::HookInput {
        session_id: "adopted-codex-worker".into(),
        cwd: root.path().to_string_lossy().into_owned(),
        hook_event_name: "UserPromptSubmit".into(),
        user_prompt: Some(turn.trim_start_matches("\x1b[200~").trim_end_matches("\x1b[201~").to_string()),
        ..Default::default()
    };
    subdir_hooks().handle_user_prompt_submit(&hook, Some(&cas_dir)).unwrap();
    let report = queue.message_delivery_report(adopted).unwrap().unwrap();
    assert_eq!(
        (report.wake_attempt, report.wake, report.recipient_receipt),
        (cas_store::WakeAttempt::Fired, cas_store::ObservationStatus::Observed, Some(cas_store::SurfacingSource::HookSurfaced)),
        "(wake attempt, turn started with this message, message read)"
    );
}
