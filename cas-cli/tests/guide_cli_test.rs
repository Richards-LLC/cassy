use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

#[test]
fn guide_token_is_read_from_stdin_and_reaches_only_a_supervisors_hitchhiker() {
    use std::io::Write;
    use std::os::{fd::FromRawFd, unix::fs::PermissionsExt};
    let temp = TempDir::new().unwrap();
    let (project, guide, stub) = (temp.path().join("acme"), temp.path().join("guide"), temp.path().join("hitchhiker"));
    std::fs::create_dir_all(project.join(".cas")).unwrap();
    std::fs::create_dir_all(&guide).unwrap();
    std::fs::write(project.join(".cas/config.toml"), "[project]\ncanonical_id = \"acme\"\n").unwrap();
    std::fs::write(
        guide.join("projects.yaml"),
        "schema_version: 1\nvault_convention:\n  dev_template: \"ps-{slug}-dev\"\n  prod_template: \"ps-{slug}-prod\"\n  shared_dev: \"ps-shared-dev\"\n  service_account_template: \"sa-ps-{slug}-dev\"\nprojects: []\n",
    )
    .unwrap();
    std::fs::write(&stub, "#!/bin/sh\n[ \"$OP_SERVICE_ACCOUNT_TOKEN\" = fixture-token ] && exit 7\n").unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let guide_process = |role: &str, args: &[&str]| {
        let mut cmd = std::process::Command::new(cas::test_paths::cas_binary());
        super::test_env_guard::scrub_child_environment(&mut cmd);
        cmd.current_dir(&project)
            .env("HOME", temp.path().join("home"))
            .env("XDG_CONFIG_HOME", temp.path().join("config"))
            .env("CAS_GUIDE_DIR", &guide)
            .env("CAS_OP_TOKENS_DIR", temp.path().join("op-tokens"))
            .env("HITCHHIKER_BIN", &stub)
            .env("CAS_AGENT_ID", "fixture-agent")
            .env("CAS_AGENT_ROLE", role)
            .arg("guide")
            .args(args);
        cmd
    };
    let guide_cmd = |role: &str, args: &[&str]| Command::from_std(guide_process(role, args));
    let exec = ["exec", "--", "secrets", "seed"];

    guide_cmd("supervisor", &["token", "status"]).assert().success().stdout(predicate::str::contains("sa-ps-acme-dev: missing"));
    let (mut master, mut slave) = (0, 0);
    // SAFETY: both out-pointers are valid, and the null name, settings and size are allowed.
    let opened = unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
    assert_eq!(opened, 0);
    // SAFETY: openpty just returned these descriptors, and nothing else owns them.
    let (mut master, slave) = unsafe { (std::fs::File::from_raw_fd(master), std::fs::File::from_raw_fd(slave)) };
    master.write_all(b"typed-token\n\x04").unwrap();
    let typed = guide_process("supervisor", &["token", "set"]).stdin(slave).output().unwrap();
    assert!(!typed.status.success(), "{typed:?}");
    guide_cmd("supervisor", &["token", "set"])
        .write_stdin("fixture-token\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("fixture-token").not());
    guide_cmd("supervisor", &["token", "status"]).assert().success().stdout(predicate::str::contains("sa-ps-acme-dev: present"));
    guide_cmd("supervisor", &exec).assert().code(7);
    guide_cmd("worker", &exec).assert().code(1);
    for role in ["worker", "supervisor"] {
        guide_cmd(role, &["secret", "reveal", "api", "API_KEY", "--vault", "dev"])
            .assert()
            .code(1)
            .stderr(predicate::str::contains("operator-only"));
    }
}
