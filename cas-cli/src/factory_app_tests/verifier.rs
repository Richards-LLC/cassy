// Drives `cas_factory_runtime::factory::daemon::runtime::gui_client::verifier_tests` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::gui_client::*;
use crate::store::{AgentStore, TaskStore, open_agent_store};
use crate::ui::factory::daemon::GuiConnection;
use cas_delivery::factory_wire::protocol::{ClientMessage, DaemonMessage, FRAME_HEADER_SIZE};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

#[tokio::test]
async fn verifier_store_lookup_runs_outside_client_input_cas_d0f6() {
    use crate::ui::factory::daemon::runtime::lifecycle::lifecycle_test_hooks;
    assert!(cas_review_facts::verdict::VERIFIER_FACTORY_STORE_BUDGET < lifecycle_test_hooks().verifier_factory_request_timeout());
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut daemon = crate::ui::factory::daemon::runtime::provisioning_tests::daemon(&root);
    daemon.queue_jobs = crate::ui::factory::daemon::runtime::prompt_queue_jobs::QueueJobs::start(
        root.clone(), daemon.app.project_scope(),
    );
    let (stream, _peer) = UnixStream::pair().unwrap();
    stream.set_nonblocking(true).unwrap();
    daemon.gui_clients.insert(7, GuiConnection {
        stream: tokio::io::unix::AsyncFd::with_interest(stream, tokio::io::Interest::READABLE).unwrap(),
        read_buf: Vec::new(), write_buf: VecDeque::new(), pane_sizes: HashMap::new(),
    });
    use cas_store::{AgentStore, TaskStore};
    let mut owner = cas_types::Agent::new_with_role(
        "owner-d0f6".into(), "owner".into(), cas_types::AgentRole::Supervisor,
    );
    owner.factory_session = Some("different-session".into());
    crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
    let task = cas_types::Task::new("cas-d0f6-review".into(), "Review".into());
    crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &root, &task.id, &owner.id, &owner.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(5), false,
    ).unwrap();
    let shared = cas_store::shared_db::shared_connection(&root.join("cas.db")).unwrap();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _guard = shared.lock().unwrap();
        held_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    held_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    {
        let _budget = cas_store::wait_budget::bound_waits_for(Duration::ZERO);
        daemon.handle_gui_message(7, ClientMessage::LaunchVerifier {
            dispatch_id: dispatch.id.clone(),
        }).await;
    }
    // Release even on the red path, so an assertion never strands the lane.
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    // No reply is sent before the real store lookup has finished off-loop.
    assert!(daemon.gui_clients[&7].write_buf.is_empty());
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            daemon.process_gui_client_input().await;
            if !daemon.gui_clients[&7].write_buf.is_empty() { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let bytes: Vec<_> = daemon.gui_clients.get_mut(&7).unwrap().write_buf.drain(..).collect();
    let reply: DaemonMessage = serde_json::from_slice(&bytes[FRAME_HEADER_SIZE..]).unwrap();
    assert!(matches!(reply, DaemonMessage::Error { client_ref: Some(id), message }
        if id == dispatch.id && message.starts_with("verifier_factory_scope:")));
}
