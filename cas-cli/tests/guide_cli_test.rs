use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

struct Fixture {
    temp: TempDir,
    project: PathBuf,
    stub: PathBuf,
}

impl Fixture {
    fn new() -> Self {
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
        Self { temp, project, stub }
    }

    fn process(&self, role: &str, args: &[&str]) -> std::process::Command {
        let path = |name: &str| self.temp.path().join(name);
        let mut cmd = std::process::Command::new(cas::test_paths::cas_binary());
        super::test_env_guard::scrub_child_environment(&mut cmd);
        cmd.current_dir(&self.project)
            .env("HOME", path("home"))
            .env("XDG_CONFIG_HOME", path("config"))
            .env("CAS_GUIDE_DIR", path("guide"))
            .env("CAS_OP_TOKENS_DIR", path("op-tokens"))
            .env("HITCHHIKER_BIN", &self.stub)
            .env("CAS_AGENT_ID", "fixture-agent")
            .env("CAS_AGENT_ROLE", role)
            .arg("guide")
            .args(args);
        cmd
    }
}

fn script(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn guide_token_is_read_from_stdin_and_reaches_only_a_supervisors_hitchhiker() {
    use std::io::Write;
    use std::os::fd::FromRawFd;
    let fixture = Fixture::new();
    script(&fixture.stub, "#!/bin/sh\n[ \"$OP_SERVICE_ACCOUNT_TOKEN\" = fixture-token ] && exit 7\n");
    let guide_process = |role: &str, args: &[&str]| fixture.process(role, args);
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
    guide_cmd("worker", &["secret", "create", "api", "API_KEY", "mistyped-secret", "--vault", "dev"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("mistyped-secret").not());
}

#[test]
fn guide_env_hands_only_project_pointers_to_op_and_secrets_only_to_ignored_files() {
    const CANARY: &str = "sk_live_canary0123456789abcdef";
    // A secret the caller pastes as an argument. The canary itself only ever comes from op or a file.
    const PASTED: &str = "sk_live_pasted0123456789abcdef";
    let fixture = Fixture::new();
    let (home, project) = (fixture.temp.path().join("home"), &fixture.project);
    let tmp = fixture.temp.path().join("tmp");
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    script(&fixture.stub, "#!/bin/sh\n[ \"$2 $3\" = \"env add-pointer\" ] && echo \"$5=$6\" >> \"$4\"\n");
    script(
        &home.join(".local/bin/op"),
        &format!(
            r#"#!/bin/sh
echo "$@" >> "$HOME/op-argv"
[ "$OP_SERVICE_ACCOUNT_TOKEN" = fixture-token ] && [ -z "$OP_RUN_NO_MASKING$AMBIENT" ] || exit 9
case "$1" in
  vault) echo '[{{"name":"ps-acme-dev"}},{{"name":"Private"}}]' ;;
  inject) cat > "$HOME/op-input"; echo "API_KEY={CANARY}"; echo {CANARY} >&2; [ ! -e "$HOME/op-fails" ] ;;
  run) cp "$3" "$HOME/op-input"; shift 4; API_KEY={CANARY} exec "$@" ;;
esac
"#
        ),
    );
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git").arg("-C").arg(project).args(args).status().unwrap();
        assert!(status.success(), "{args:?}");
    };
    git(&["init", "-q"]);
    let put = |path: &str, text: &str| std::fs::write(project.join(path), text).unwrap();
    // Every run also proves that no output carries a secret or the token.
    let run = |role: &str, args: &[&str]| {
        let mut cmd = fixture.process(role, args);
        cmd.env("TMPDIR", &tmp).env("OP_RUN_NO_MASKING", "true").env("AMBIENT", "op://Private/login/password");
        let output = cmd.output().unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(!text.contains("canary") && !text.contains("pasted") && !text.contains("fixture-token"), "{args:?} showed a secret");
        (output.status.code(), text)
    };
    let refused = |args: &[&str], why: &str| {
        let (code, text) = run("supervisor", args);
        assert!(code == Some(1) && text.contains(why), "{args:?}: {code:?} {text}");
    };
    let op_ran = || home.join("op-argv").exists();
    let inject = ["env", "inject"];

    // The pointer file: made by hitchhiker, for this project's vaults only.
    refused(&["env", "add-pointer", "API_KEY", "op://Private/api/key"], "line 1");
    refused(&["env", "add-pointer", "API_KEY", PASTED], "line 1");
    assert_eq!(run("supervisor", &["env", "add-pointer", "API_KEY", "=", PASTED]).0, Some(2));
    assert!(!project.join(".env.op").exists());
    refused(&["env", "check"], "does not exist");
    Command::from_std(fixture.process("supervisor", &["token", "set"])).write_stdin("fixture-token\n").assert().success();
    assert_eq!(run("supervisor", &["env", "add-pointer", "API_KEY", "op://ps-acme-dev/api/key"]).0, Some(0));

    // Everything unsafe is refused before op starts.
    put(".gitignore", ".env\n.env.tracked\n");
    for (line, why) in [
        ("A=op://Private/api/key", "not op://<project vault>"),
        ("A=op://ps-other-dev/api/key", "not this project's"),
        ("A=op://ps-acme-dev/key", "not op://<project vault>"),
        (&format!("API_KEY={CANARY}"), "looks like it contains a secret"),
        ("MYSQL_PWD=canary", "looks like it contains a secret"),
        ("DB_PW=canary", "looks like it contains a secret"),
        ("A=op:/ps-acme-dev/api/key", "not op://<project vault>"),
        ("A=\"op//ps-acme-dev/api/key\"", "not op://<project vault>"),
        ("A=$OP_SERVICE_ACCOUNT_TOKEN", "op could expand"),
        ("A=${NONE:-op:}//ps-other-dev/api/key", "op could expand"),
    ] {
        put(".env.op", &format!("OK=op://ps-acme-dev/api/key\n{line}\n"));
        refused(&inject, why);
        refused(&["env", "run", "--", "true"], "line 2");
    }
    put(".env.op", "# was op://Private/api/key\nAPI_KEY=op://ps-acme-dev/api/key\nLOG_LEVEL=debug\n");
    symlink(fixture.temp.path(), project.join("out")).unwrap();
    refused(&["env", "inject", "--to", "../.env"], "must stay inside");
    refused(&["env", "inject", "--to", "./out/.env"], "must stay inside");
    refused(&["env", "inject", "--to", "notes.txt"], "must be named");
    refused(&["env", "inject", "--to", ".env.staging"], "does not ignore it");
    put(".env.tracked", "");
    git(&["add", "-f", ".env.tracked"]);
    std::fs::remove_file(project.join(".env.tracked")).unwrap();
    refused(&["env", "inject", "--to", ".env.tracked"], "Git tracks");
    let (code, text) = run("worker", &inject);
    assert!(code == Some(1) && text.contains("only a supervisor"), "{text}");
    assert!(!op_ran());

    // A failed op leaves no file. A good one gets only the checked pairs.
    std::fs::write(home.join("op-fails"), "").unwrap();
    refused(&inject, "nothing was written");
    assert!(!project.join(".env").exists());
    std::fs::remove_file(home.join("op-fails")).unwrap();
    assert_eq!(run("supervisor", &inject).0, Some(0));
    let env = project.join(".env");
    assert_eq!(std::fs::read_to_string(&env).unwrap(), format!("API_KEY={CANARY}\n"));
    assert_eq!(env.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let input = || std::fs::read_to_string(home.join("op-input")).unwrap();
    assert_eq!(input(), "API_KEY=\"op://ps-acme-dev/api/key\"\nLOG_LEVEL=debug\n");
    refused(&inject, "already exists");

    std::fs::remove_file(home.join("op-input")).unwrap();
    let uses_it = "[ \"API_KEY=$API_KEY\" = \"$(cat .env)\" ] && [ -z \"$OP_SERVICE_ACCOUNT_TOKEN\" ] && exit 7";
    assert_eq!(run("supervisor", &["env", "run", "--", "sh", "-c", uses_it]).0, Some(7));
    assert_eq!(input(), "API_KEY=\"op://ps-acme-dev/api/key\"\nLOG_LEVEL=debug\n");

    let (code, text) = run("supervisor", &["env", "check"]);
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(code, Some(0));
    assert_eq!((&report["ready"], &report["env_ignored"]), (&true.into(), &true.into()), "{report}");
    assert_eq!(report["vaults"], serde_json::json!(["ps-acme-dev"]));

    put(".env.op", "API_KEY=op://ps-acme-dev/api/key\nA=op://Private/api/key\n");
    let (code, text) = run("supervisor", &["env", "check"]);
    let report: serde_json::Value = serde_json::from_str(text.split_inclusive("\n}").next().unwrap()).unwrap();
    assert_eq!((code, &report["ready"], &report["fix"]), (Some(1), &false.into(), &"correct the listed issues".into()), "{report}");

    let argv = std::fs::read_to_string(home.join("op-argv")).unwrap();
    assert!(!argv.contains("canary") && !argv.contains("fixture-token"), "{argv}");
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0, "a temporary file was left behind");
}
