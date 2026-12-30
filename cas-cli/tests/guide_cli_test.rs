use super::cli_test::cas_cmd;
use predicates::prelude::*;
use tempfile::TempDir;

#[test]
fn guide_token_is_read_from_stdin_and_reaches_only_a_supervisors_hitchhiker() {
    use std::os::unix::fs::PermissionsExt;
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
    let guide_cmd = |role: &str, args: &[&str]| {
        let mut cmd = cas_cmd(temp.path());
        cmd.current_dir(&project)
            .env("CAS_GUIDE_DIR", &guide)
            .env("CAS_OP_TOKENS_DIR", temp.path().join("op-tokens"))
            .env("HITCHHIKER_BIN", &stub)
            .env("CAS_AGENT_ID", "fixture-agent")
            .env("CAS_AGENT_ROLE", role)
            .arg("guide")
            .args(args);
        cmd
    };
    let exec = ["exec", "--", "secrets", "seed"];

    guide_cmd("supervisor", &["token", "status"]).assert().success().stdout(predicate::str::contains("sa-ps-acme-dev: missing"));
    guide_cmd("supervisor", &["token", "set"])
        .write_stdin("fixture-token\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("fixture-token").not());
    guide_cmd("supervisor", &["token", "status"]).assert().success().stdout(predicate::str::contains("sa-ps-acme-dev: present"));
    guide_cmd("supervisor", &exec).assert().code(7);
    guide_cmd("worker", &exec).assert().code(1);
}
