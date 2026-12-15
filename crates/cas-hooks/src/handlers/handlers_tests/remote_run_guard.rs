//! cas-1cc5c: the Dec 4 prowl runaway. A stdin python script that spawns
//! worker processes is refused over ssh, and a long remote interpreter or job
//! needs a remote `timeout`. The first test replays the incident's command.
use crate::hooks::handlers::handle_pre_tool_use;
use crate::hooks::handlers::pre_tool_test_helpers::pretool_blocked;
use crate::test_env_guard::TestEnvGuard;
use cas_core::hooks::types::HookInput;
use serde_json::{Value, json};
use std::path::Path;

fn h57_refuses(tool_input: Value, cwd: &Path) -> bool {
    let input = HookInput {
        session_id: "remote-run-fixture".into(),
        cwd: cwd.to_string_lossy().into_owned(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some("Bash".into()),
        tool_input: Some(tool_input),
        ..HookInput::default()
    };
    let output = handle_pre_tool_use(&input, None).unwrap();
    pretool_blocked(&output)
        && serde_json::to_value(&output)
            .unwrap()
            .pointer("/hookSpecificOutput/permissionDecisionReason")
            .and_then(Value::as_str)
            .is_some_and(|reason| crate::gates::codes_in(reason).contains(&"H-57"))
}

/// Dec 4, 9:01 AM ET: the generator rewrites `extract.py` into
/// `extract_stdout.py` and the same command pipes the new file to prowl.
fn incident(dir: &Path) -> String {
    format!(
        "cd {dir}; python3 - <<'EOF'\n\
         s=open('extract.py').read()\n\
         s=s.replace(\"Pool(min(24, os.cpu_count() or 4)) as pool:\", \"sf = cf = sys.stdout\\n    with Pool(min(8, os.cpu_count() or 4)) as pool:\")\n\
         open('extract_stdout.py','w').write(s)\n\
         EOF\n\
         tail -15 extract_stdout.py; ssh prowl 'python3 -I - x' < extract_stdout.py > prowl/raw.tsv 2> prowl/err.txt; wc -l prowl/raw.tsv; tail -3 prowl/err.txt; grep -c '^S' prowl/raw.tsv",
        dir = dir.display()
    )
}

#[test]
fn cas_1cc5c_stdin_script_with_worker_processes_is_refused_over_ssh() {
    let _env = TestEnvGuard::temp_home();
    let staging = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let dir = staging.path();
    std::fs::write(
        dir.join("extract.py"),
        "import json, os\nfrom multiprocessing import Pool\nPool(8)\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("plain.py"),
        "import json, os\nprint(os.getcwd())\n",
    )
    .unwrap();
    let plain_incident = incident(dir).replace("extract.py", "plain.py");
    let dir = dir.display();
    for (command, expected) in [
        (incident(staging.path()), true),
        (
            format!("cd {dir} && cat extract.py | ssh prowl python3 -"),
            true,
        ),
        (
            "ssh prowl python3 - <<'EOF'\nfrom concurrent.futures import ProcessPoolExecutor\nEOF"
                .into(),
            true,
        ),
        (
            "<<'REMOTE' ssh prowl python3 -\nimport multiprocessing\nREMOTE".into(),
            true,
        ),
        (
            "ssh prowl python3 - <<'REMOTE' $(true)\nimport multiprocessing\nREMOTE".into(),
            true,
        ),
        (plain_incident, false),
        (
            format!("cd {dir}; ssh prowl 'python3 -I - x' < plain.py"),
            false,
        ),
        (
            "ssh prowl python3 - <<'EOF'\nimport os\nprint(os.getcwd())\nEOF".into(),
            false,
        ),
        (
            "ssh prowl python3 - <<'EOF'\nfrom concurrent.futures import ThreadPoolExecutor\nEOF"
                .into(),
            false,
        ),
        (
            "python3 -c 'import multiprocessing; print(1)'; ssh prowl python3 - <<'EOF'\nprint('ok')\nEOF"
                .into(),
            true,
        ),
        (
            "python3 - <<'LOCAL'; ssh prowl python3 - <<'REMOTE'\nimport multiprocessing\nLOCAL\nprint('ok')\nREMOTE"
                .into(),
            true,
        ),
        (
            "printf 'from multiprocessing import Pool\\nPool(8)\\n' | bash -c 'ssh prowl python3 -'"
                .into(),
            true,
        ),
        (
            format!(
                "cd {dir}; scp extract.py prowl:/tmp/extract.py && ssh prowl 'timeout 300 python3 /tmp/extract.py'"
            ),
            false,
        ),
    ] {
        assert_eq!(
            h57_refuses(json!({"command": command}), elsewhere.path()),
            expected,
            "{command}"
        );
    }
}

#[test]
fn cas_1cc5c_long_remote_run_needs_a_remote_timeout() {
    let _env = TestEnvGuard::temp_home();
    let cwd = tempfile::tempdir().unwrap();
    for (tool_input, expected) in [
        (
            json!({"command": "ssh prowl 'python3 /tmp/extract.py x'", "run_in_background": true}),
            true,
        ),
        (
            json!({"command": "ssh prowl python3 /tmp/extract.py", "timeout": 300000}),
            true,
        ),
        (
            json!({"command": "timeout 550 ssh prowl 'python3 /tmp/extract.py'"}),
            true,
        ),
        (
            json!({"command": "ssh prowl 'cd ~/cassy && cargo build --release'", "run_in_background": true}),
            true,
        ),
        (
            json!({"command": "ssh prowl 'timeout 1 true; python3 /tmp/extract.py'", "run_in_background": true}),
            true,
        ),
        (
            json!({"command": "ssh prowl \"bash -lc 'python3 /tmp/extract.py'\"", "run_in_background": true}),
            true,
        ),
        (
            json!({"command": "ssh prowl 'timeout 300 python3 /tmp/extract.py'", "run_in_background": true}),
            false,
        ),
        (
            json!({"command": "ssh prowl 'timeout 300 bash -lc \"python3 /tmp/extract.py\"'", "run_in_background": true}),
            false,
        ),
        (
            json!({"command": "ssh prowl 'cd ~/cassy && gtimeout 3000 cargo build --release'", "run_in_background": true}),
            false,
        ),
        (
            json!({"command": "ssh prowl uptime", "run_in_background": true}),
            false,
        ),
        (
            json!({"command": "ssh prowl python3 /tmp/extract.py"}),
            false,
        ),
        (json!({"command": "ssh prowl python3 -c 'print(1)'"}), false),
    ] {
        assert_eq!(
            h57_refuses(tool_input.clone(), cwd.path()),
            expected,
            "{tool_input}"
        );
    }
}
