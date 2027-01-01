//! `daemon_session_identity` tests that need nothing from the `cas` application.

use crate::daemon::register_session_start_agent;
use crate::store::init_cas_dir;
use cas_runtime::process_liveness::stamp_pid_fingerprint;
use crate::test_env_guard::TestEnvGuard;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn agy_hooks_and_mcp_own_their_identity_while_another_agy_stays_nested_cas_92f3() {
    use crate::agent_id::{agy_harness_above_wrappers, get_parent_of_pid, mcp_front_harness};
    use crate::bounded_process::Command;
    use crate::daemon::{ensure_factory_process_owner, stamp_harness_parent_fingerprint};
    use std::io::BufRead;
    use std::process::Stdio;

    const TEST: &str = "mcp_tests::daemon_session_identity::agy_hooks_and_mcp_own_their_identity_while_another_agy_stays_nested_cas_92f3";
    if let Ok(stage) = std::env::var("CAS_AGY_BACKEND_TEST") {
        let front = std::os::unix::process::parent_id();
        let launcher = get_parent_of_pid(front).unwrap();
        let harness = mcp_front_harness(launcher);
        assert_eq!(Some(harness), get_parent_of_pid(launcher));
        crate::agent_id::bind_mcp_front_harness(harness).unwrap();
        let root = std::path::PathBuf::from(std::env::var_os("CAS_ROOT").unwrap());
        let agents = crate::store::open_agent_store(&root).unwrap();
        let core = crate::CasCore::with_daemon(root.clone(), None, None);
        let id = "wrapped-supervisor";
        if stage == "eager" {
            assert_eq!(core.get_agent_id().unwrap(), id);
            assert_eq!(agents.get(id).unwrap().ppid, Some(harness));
            register_session_start_agent(&root, agents.as_ref(), id, Some("wrapped"),
                Some("supervisor"), harness, None).unwrap();
        }
        assert_eq!(agents.get(id).unwrap().pid, Some(harness));
        assert_eq!(core.get_registered_agent_id_read_only().unwrap(), id);
        assert_eq!(core.get_agent_id().unwrap(), id);
        return;
    }

    struct Live(std::process::Child);
    impl Drop for Live {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.wait();
        }
    }
    let mut env = TestEnvGuard::temp_home();
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // Homebrew's `agy` execs a binary named `antigravity`.
    for name in ["agy", "antigravity"] {
        std::os::unix::fs::symlink("/bin/sh", bin.join(name)).unwrap();
    }
    std::os::unix::fs::symlink("/bin/sh", bin.join("cas")).unwrap();
    let agy = |name: &str| {
        let mut child = Command::new(bin.join(name))
            .env("MCP", bin.join("cas"))
            .env("FRONT", r#"echo $$; "$MCP" -c 'echo $$; read a' serve --backend; read b"#)
            .env("LAUNCHER", r#"echo $$; "$MCP" -c "$FRONT" serve; read c"#)
            .args(["-c", r#"/bin/sh -c "$LAUNCHER"; read d"#])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let mut pid = || lines.next().unwrap().unwrap().parse::<u32>().unwrap();
        (Live(child), pid(), pid(), pid())
    };
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let root = init_cas_dir(&project).unwrap();
    env.set("CAS_FACTORY_SESSION", "factory-agy");
    let agents = crate::store::open_agent_store(&root).unwrap();
    let (agy_owner, shell, front, backend) = agy("antigravity");
    let harness = agy_owner.0.id();
    let hook_pid = agy_harness_above_wrappers(shell).unwrap();
    assert_eq!(hook_pid, harness, "the launcher belongs to agy");

    use cas_runtime::server_signals::read_pid_starttime;
    let path = root.join("mcp-fronts").join(format!("{front}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut report = serde_json::json!({
        "front_pid":front, "backend_pid":backend, "harness_pid":harness,
        "front_version":"1", "backend_version":"2",
        "front_starttime":read_pid_starttime(front).unwrap(),
        "backend_starttime":read_pid_starttime(backend).unwrap(),
    });
    let serving = |report: &serde_json::Value| {
        std::fs::write(&path, serde_json::to_vec(report).unwrap()).unwrap();
        crate::serving_state(&root, front)
    };
    assert!(serving(&report).is_none());
    for stamp in [None, Some(0), Some(u64::MAX)] {
        report["harness_starttime"] = serde_json::json!(stamp);
        assert!(serving(&report).is_none());
    }
    report["harness_starttime"] = serde_json::json!(read_pid_starttime(harness).unwrap());
    assert_eq!(serving(&report).unwrap().harness_pid, harness);

    for name in ["claude", "codex", "grok", "opencode"] {
        let program = bin.join(name);
        std::fs::copy("/bin/sh", &program).unwrap();
        let direct = Live(Command::new(program).args(["-c", "read x"])
            .stdin(Stdio::piped()).spawn().unwrap());
        let parent = direct.0.id();
        assert_eq!(agy_harness_above_wrappers(parent), None);
        assert_eq!(mcp_front_harness(parent), parent);

        // A restarted MCP child must still match the live, stamped parent.
        let (mut row, _) = register_session_start_agent(&root, agents.as_ref(), name,
            Some(name), Some("supervisor"), parent, None).unwrap();
        row.pid = Some(i32::MAX as u32);
        row.ppid = Some(parent);
        stamp_harness_parent_fingerprint(&mut row, parent);
        agents.register(&row).unwrap();
        ensure_factory_process_owner(agents.as_ref(), &row.id, Some(std::process::id()), Some(parent))
            .expect("replacement MCP server belongs to the same harness");
    }
    let output = Command::new(bin.join("agy"))
        .env("CAS_ROOT", &root).env("CAS_AGENT_NAME", "wrapped")
        .env("CAS_FACTORY_MODE", "1").env("CAS_AGENT_ROLE", "supervisor")
        .env("CAS_SESSION_ID", "wrapped-supervisor")
        .env("TEST", TEST).env("EXE", std::env::current_exe().unwrap())
        .env("MCP", bin.join("cas"))
        .env("FRONT", r#"for stage in eager replacement; do CAS_AGY_BACKEND_TEST=$stage "$EXE" --exact "$TEST" --nocapture || exit 1; done"#)
        .env("LAUNCHER", r#""$MCP" -c "$FRONT" serve; exit $?"#)
        .args(["-c", r#"/bin/sh -c "$LAUNCHER"; exit $?"#])
        .output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(stdout.matches("1 passed").count(), 2, "{stdout}");

    let (mut row, _) = register_session_start_agent(
        &root, agents.as_ref(), "agy-supervisor", Some("kind-heron-37"), Some("supervisor"),
        hook_pid, None,
    )
    .unwrap();
    ensure_factory_process_owner(agents.as_ref(), &row.id, Some(backend), Some(harness))
        .expect("agy's own MCP owns the row its SessionStart registered");

    let (nested, _, _, nested_backend) = agy("antigravity");
    for (pid, ppid, stamped) in [
        (backend, Some(harness), true),
        (backend, Some(harness), false),
        (backend, Some(front), false),
        (backend, Some(shell), false),
        (front, None, false),
    ] {
        row.pid = Some(pid);
        stamp_pid_fingerprint(&mut row, pid);
        row.ppid = ppid;
        row.metadata.remove("ppid_starttime");
        if stamped {
            stamp_harness_parent_fingerprint(&mut row, harness);
        }
        agents.register(&row).unwrap();
        ensure_factory_process_owner(agents.as_ref(), &row.id, Some(hook_pid), None)
            .expect("agy's own hook owns the row its MCP registered");
        for (pid, ppid) in [(nested.0.id(), None), (nested_backend, Some(nested.0.id()))] {
            assert!(
                ensure_factory_process_owner(agents.as_ref(), &row.id, Some(pid), ppid).is_err(),
                "nested agy ({pid}, {ppid:?}) must not own the supervisor's identity"
            );
        }
    }
    row.ppid = Some(harness);
    row.metadata.insert("ppid_starttime".into(), "0".into());
    agents.register(&row).unwrap();
    assert!(ensure_factory_process_owner(agents.as_ref(), &row.id, Some(hook_pid), None).is_err(),
        "a stale fingerprint must never fall back to live ancestry");
}
