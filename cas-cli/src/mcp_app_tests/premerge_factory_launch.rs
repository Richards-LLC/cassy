//! MCP tests from `crates/cas-mcp-server/src/tools/core/workflow/premerge_verification/factory_launch.rs` that need the `cas` application.
#![cfg(target_os = "linux")]

use crate::mcp::tools::core::workflow_bindings::test_fixtures::{
    ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, PROTOCOL_VERSION, SessionState,
    decode_length, encode_message, gui_socket_path, local_gui_capabilities,
};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;

use cas_types::{Task, VerificationStatus};

use crate::bounded_process::Command;
use crate::mcp::CasCore;
use crate::mcp::tools::core::workflow::premerge_verification::automatic;
use crate::mcp::tools::core::workflow::premerge_verification::factory_launch::launch;

fn user_namespaces_available() -> bool {
    Command::new("bwrap")
        .args(["--dev-bind", "/", "/", "--unshare-user", "--", "true"])
        .output()
        .is_ok_and(|output| output.status.success())
}

#[test]
fn factory_review_starts_outside_worker_userns_cas_343d() {
    const CANDIDATE_DATA: &[u8] = &[0, 1, 2, 127, 255];
    let role = std::env::var("CAS_TEST_BROKER_ROLE").unwrap_or_default();
    let exact = format!(
        "{}::factory_review_starts_outside_worker_userns_cas_343d",
        module_path!().split_once("::").unwrap().1
    );
    if role == "worker" {
        let root = PathBuf::from(std::env::var_os("CAS_TEST_BROKER_ROOT").unwrap());
        let daemon =
            crate::mcp::daemon::EmbeddedDaemon::new(crate::mcp::daemon::EmbeddedDaemonConfig {
                cas_root: root.clone(),
                ..Default::default()
            });
        let core = CasCore::with_daemon(root.clone(), None, Some(std::sync::Arc::new(daemon)));
        let task = core
            .open_task_store()
            .unwrap()
            .get("cas-broker343d")
            .unwrap();
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id)
            .unwrap()
            .unwrap();
        automatic::launch(&core, &task, &dispatch)
            .unwrap()
            .unwrap()
            .join()
            .unwrap();
        return;
    }
    if role == "host" {
        let root = PathBuf::from(std::env::var_os("CAS_TEST_BROKER_ROOT").unwrap());
        let session = std::env::var("CAS_TEST_BROKER_SESSION").unwrap();
        let socket = gui_socket_path(&session);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(socket).unwrap();
        // A completion pipe distinguishes a failed worker from a broker request;
        // no sleeps or assumed startup delay stand in for the actual event.
        let mut command = Command::new("bwrap");
        command
            .args(["--dev-bind", "/", "/", "--unshare-user", "--"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", &exact, "--nocapture"])
            .env("CAS_TEST_BROKER_ROLE", "worker");
        let (done, mut signal) = UnixStream::pair().unwrap();
        let output = std::sync::Arc::new(std::sync::Mutex::new(None));
        let captured = output.clone();
        let process = std::thread::spawn(move || {
            *captured.lock().unwrap() = Some(command.output().unwrap());
            signal.write_all(&[1]).unwrap();
        });
        let mut fds = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: done.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        assert!(unsafe { libc::poll(fds.as_mut_ptr(), 2, 10000) } > 0);
        assert_ne!(
            fds[0].revents & libc::POLLIN,
            0,
            "worker finished without requesting daemon launch: {:?}",
            output.lock().unwrap()
        );
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .write_all(
                &encode_message(&DaemonMessage::Welcome {
                    session_name: session.clone(),
                    state: SessionState {
                        queued_reload_reason: None,
                        queued_reload_requires_restart: false,
                        focused_pane: None,
                        panes: vec![],
                        epic_id: None,
                        epic_title: None,
                        cols: 80,
                        rows: 24,
                    },
                    scrollback: None,
                    protocol_version: PROTOCOL_VERSION,
                    capabilities: local_gui_capabilities(),
                    pane_bootstrap: vec![],
                    supervisor_commands: Vec::new(),
                })
                .unwrap(),
            )
            .unwrap();
        let mut header = [0; FRAME_HEADER_SIZE];
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.read_exact(&mut header).unwrap();
        let mut body = vec![0; decode_length(&header)];
        stream.read_exact(&mut body).unwrap();
        let ClientMessage::LaunchVerifier { dispatch_id } =
            serde_json::from_slice(&body).unwrap()
        else {
            panic!("wrong control")
        };
        assert!(launch(&root, "different-session", &dispatch_id).is_err());
        assert_eq!(
            cas_store::get_verification_dispatch(&root, &dispatch_id)
                .unwrap()
                .state,
            cas_types::VerificationDispatchState::Pending
        );
        let review = launch(&root, &session, &dispatch_id).unwrap().unwrap();
        stream
            .write_all(
                &encode_message(&DaemonMessage::VerifierLaunched {
                    dispatch_id: dispatch_id.clone(),
                })
                .unwrap(),
            )
            .unwrap();
        review.join().unwrap();
        process.join().unwrap();
        let result = output.lock().unwrap().take().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch_id)
            .unwrap()
            .unwrap();
        assert_eq!(verdict.status, VerificationStatus::Approved);
        assert_eq!(
            verdict.provenance,
            cas_types::VerificationProvenance::TaskVerifier
        );
        let marker = PathBuf::from(std::env::var_os("CAS_TEST_BROKER_MARKER").unwrap());
        assert_eq!(std::fs::read(&marker).unwrap(), CANDIDATE_DATA);
        assert_eq!(
            std::fs::read_to_string(marker.with_extension("namespace"))
                .unwrap()
                .trim(),
            std::fs::read_link("/proc/self/ns/user")
                .unwrap()
                .to_str()
                .unwrap()
        );
        return;
    }
    // The worker role runs under bwrap's user namespace. Hosts that refuse
    // unprivileged namespaces (a factory worker session on soundwave) cannot
    // exercise it; lane CI and the merge queue still do.
    if !user_namespaces_available() {
        eprintln!("skipping {exact}: bwrap cannot create a user namespace on this host");
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let project = home.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let root = crate::store::init_cas_dir(&project).unwrap();
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    std::fs::write(&codex, r#"#!/bin/sh
set -eu
if [ "$1" = --version ]; then echo 'codex-cli 9.9.9'; exit 0; fi
if [ "$1" = login ]; then [ -f "$CODEX_HOME/auth.json" ] || exit 1; echo 'Logged in using ChatGPT'; exit 0; fi
out=''
while [ "$#" -gt 0 ]; do
    if [ "$1" = --output-last-message ]; then shift; out=$1; fi
    shift
done
readlink /proc/self/ns/user > "${CAS_TEST_BROKER_MARKER%.*}.namespace"
bwrap --ro-bind / / --proc /proc --dev /dev -- /bin/sh -c 'cat "$1"; ! printf mutation >> "$1"' sh "$CAS_TEST_BROKER_INPUT" > "$CAS_TEST_BROKER_MARKER"
printf '%s' '{"status":"approved","summary":"Candidate read; write denied","confidence":0.95,"files_reviewed":"proof.data","issues":"[]"}' > "$out"
"#).unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::create_dir_all(home.join(".codex-review")).unwrap();
    std::fs::write(home.join(".codex-review/auth.json"), "{}").unwrap();
    let session = format!("broker343d-{}", std::process::id());
    let mut owner = cas_types::Agent::new_with_role(
        "broker-owner".into(),
        "supervisor".into(),
        cas_types::AgentRole::Supervisor,
    );
    owner.factory_session = Some(session.clone());
    crate::store::open_agent_store(&root)
        .unwrap()
        .register(&owner)
        .unwrap();
    let mut task = Task::new("cas-broker343d".into(), "Read protected candidate".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.pending_verification = true;
    crate::store::open_task_store(&root)
        .unwrap()
        .add(&task)
        .unwrap();
    cas_store::create_verification_dispatch_bound(
        &root,
        &task.id,
        &owner.id,
        &owner.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(5),
        false,
    )
    .unwrap();
    let input = project.join("proof.data");
    std::fs::write(&input, CANDIDATE_DATA).unwrap();
    let marker = home.join("read.marker");
    let path = std::env::join_paths([bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &exact, "--nocapture"])
        .env("PATH", path)
        .env_remove("CODEX_HOME")
        .env("CAS_TEST_HUB_PATH", bin)
        .env("CAS_TEST_BROKER_ROLE", "host")
        .env("CAS_TEST_BROKER_ROOT", &root)
        .env("CAS_TEST_BROKER_SESSION", session)
        .env("CAS_TEST_BROKER_INPUT", &input)
        .env("CAS_TEST_BROKER_MARKER", marker)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(std::fs::read(input).unwrap(), CANDIDATE_DATA);
    env.remove("CAS_TEST_BROKER_ROLE");
}
