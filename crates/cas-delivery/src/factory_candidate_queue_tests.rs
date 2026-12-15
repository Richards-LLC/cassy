//! The candidate runner's sandbox, without the `cas` application. Requests
//! through MCP and the runner's builds are tested from
//! `cas-cli/src/delivery_app_tests/factory_candidate_queue.rs`.

use std::path::Path;

use tempfile::TempDir;

use super::*;
use crate::test_env_guard::TestEnvGuard;

#[test]
fn sandbox_probe_runs_the_real_sandbox_from_this_process() {
    let os = std::env::consts::OS;
    if !matches!(os, "linux" | "macos") {
        let reason = sandbox_problem(os, sandbox_tool(os), Path::new("true")).unwrap();
        eprintln!("SKIP real sandbox probe: {reason}");
        return;
    }
    assert_eq!(
        sandbox_problem(os, sandbox_tool(os), Path::new("true")).is_none(),
        sandbox_available()
    );
    assert!(sandbox_problem(os, "cas-test-no-such-sandbox", Path::new("true")).is_some());
}

#[test]
fn macos_builds_in_a_seatbelt_sandbox_that_hides_the_credential_stores() {
    let mut env = TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    let store = temp.path().join("operator-store");
    std::fs::create_dir(&store).unwrap();
    env.set("VERCEL_CONFIG_DIR", &store);
    // Takes `sandbox-exec`'s `-D name=value` and `-p profile` flags, then runs the program.
    let stand_in = temp.path().join("sandbox-exec");
    crate::test_paths::warm_stub(
        &stand_in,
        "#!/bin/sh\nwhile [ \"$1\" = -D ] || [ \"$1\" = -p ]; do shift 2; done\nexec \"$@\"\n",
    );
    let stand_in = stand_in.to_str().unwrap();

    assert_eq!(sandbox_problem("macos", stand_in, Path::new("/bin/echo")), None);
    let command = sandboxed_command("macos", stand_in, Path::new("/opt/cas")).unwrap();
    let args: Vec<_> = command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
    let parameter = args
        .iter()
        .find(|arg| arg.ends_with(&format!("={}", store.display())))
        .expect("the store is passed as a parameter");
    let name = parameter.split('=').next().unwrap();
    let profile = &args[args.iter().position(|arg| arg == "-p").unwrap() + 1];
    assert!(profile.contains("(allow default)"), "{profile}");
    assert!(
        profile.contains(&format!("(deny file-read* file-write* (subpath (param \"{name}\")))")),
        "{profile}"
    );
    assert_eq!(args.last().unwrap(), "/opt/cas");

    assert!(sandbox_problem("windows", "bwrap", Path::new("/bin/echo")).is_some());
}

#[test]
fn only_the_runner_owner_can_publish_sandbox_availability() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let owner = initialize_runner(root, || Some("owner sandbox unavailable".into())).unwrap().unwrap();
    assert!(initialize_runner(root, || panic!("a second daemon must not probe or publish")).unwrap().is_none());
    assert_eq!(sandbox_refusal(root).as_deref(), Some("owner sandbox unavailable"));
    drop(owner);
    let _successor = initialize_runner(root, || None).unwrap().unwrap();
    assert!(sandbox_refusal(root).is_none(), "the new owner clears the old refusal");
}

#[cfg(target_os = "linux")]
#[test]
fn sandbox_probe_has_a_heartbeat_and_an_execution_deadline() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let _owner = initialize_runner(root, || {
        assert!(runner_is_live(root), "publish a heartbeat before probing");
        let result = run_sandbox_probe(crate::bounded_process::Command::new("true"), |_| Duration::MAX);
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        Some("sandbox probe timed out".into())
    }).unwrap().unwrap();
    let _ = sandbox_refusal(root).unwrap();
}
