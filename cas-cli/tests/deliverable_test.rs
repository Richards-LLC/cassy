//! `cas deliverable` verbs through the real CLI.

use std::fs;
use std::path::Path;
use std::process::Command as ProcessCommand;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

fn cas_cmd(project: &Path) -> Command {
    let home = project.join(".test-home");
    let xdg = project.join(".test-xdg-config");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&xdg).unwrap();
    let mut command = Command::new(cas::test_paths::cas_binary());
    command
        .current_dir(project)
        .env("HOME", home).env_remove("CODEX_HOME")
        .env("XDG_CONFIG_HOME", xdg)
        .env_remove("CAS_ROOT")
        .env("CAS_SKIP_FACTORY_TOOLING", "1");
    command
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = ProcessCommand::new("git")
        .current_dir(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn assert_no_capture_checkouts(cas_root: &Path) {
    // The budget can expire before staging creates tmp at all.
    let mut entries = match fs::read_dir(cas_root.join("tmp")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => panic!("could not inspect capture checkouts: {error}"),
    };
    assert!(!entries.any(|entry| {
        let entry = entry.unwrap();
        entry.file_type().unwrap().is_dir()
            && entry.file_name().to_string_lossy().starts_with("capture-")
            && entry.file_name() != "capture-ports"
    }));
}

/// The budget can expire before the process starts, leaving no PID file.
#[cfg(unix)]
fn assert_recorded_processes_gone(pid_file: &Path) {
    let pids = match fs::read_to_string(pid_file) {
        Ok(pids) => pids,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => panic!("could not read capture process evidence: {error}"),
    };
    for pid in pids.split_whitespace() {
        if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
            assert!(
                stat.split_whitespace().nth(2) == Some("Z"),
                "capture process still running: {stat}"
            );
        }
    }
}

/// Pair selection verifies the bytes and never promotes a missing side into
/// report evidence, even when an input incorrectly puts it in pairs[].
#[test]
fn deliverable_pairs_excludes_one_sided_and_tampered_captures() {
    use sha2::{Digest, Sha256};
    let project = TempDir::new().unwrap();
    let root = project.path();
    let dir = root.join("pairs");
    fs::create_dir_all(&dir).unwrap();
    let png = b"\x89PNG\r\n\x1a\nfixture";
    let jpg = b"\xff\xd8\xfffixture\xff\xd9";
    let side = |name: &str| {
        fs::write(dir.join(format!("{name}.png")), png).unwrap();
        fs::write(dir.join(format!("{name}.jpg")), jpg).unwrap();
        serde_json::json!({"png":format!("{name}.png"),"jpg":format!("{name}.jpg"),
            "sha256":format!("{:x}",Sha256::digest(png)),
            "jpg_sha256":format!("{:x}",Sha256::digest(jpg)),
            "ref":"fixture","source":"fixture","captured_at":"2026-10-26T00:00:00Z"})
    };
    let before = side("roster.before");
    let after = side("roster.after");
    fs::write(dir.join("pairs.json"), serde_json::to_vec(&serde_json::json!({
        "schema":2,"task_id":"cas-fixture","base_sha":"base","head_sha":"head","origin":"fixture",
        "pairs":[
            {"id":"roster","surface":"drivers","viewport":[1280,800],"scheme":"light","masked":[".email"],"before":before,"after":after},
            {"id":"missing","surface":"drivers","viewport":[1280,800],"scheme":"light","masked":[".email"],"before":before}
        ],"unpaired":[]
    })).unwrap()).unwrap();
    let invoke = || {
        let result = cas_cmd(root)
            .args([
                "--json",
                "deliverable",
                "pairs",
                "--task",
                "cas-fixture",
                "--dir",
            ])
            .arg(&dir)
            .assert()
            .code(1);
        serde_json::from_slice::<Value>(&result.get_output().stdout).unwrap()
    };
    let receipt = invoke();
    assert_eq!(receipt["pairs"].as_array().unwrap().len(), 1, "{receipt}");
    assert_eq!(receipt["pairs"][0]["id"], "roster");
    assert_eq!(receipt["unpaired"].as_array().unwrap().len(), 1);
    // Resolve the actual commit range through the shared provenance resolver.
    // A subject that merely looks like a task is deliberately left unlinked.
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["commit", "--allow-empty", "-q", "-m", "base"]);
    let base = git(root, &["rev-parse", "HEAD"]);
    git(
        root,
        &["commit", "--allow-empty", "-q", "-m", "anchored delivery"],
    );
    let anchored = git(root, &["rev-parse", "HEAD"]);
    git(
        root,
        &[
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "looks like cas-fiction but has no provenance",
        ],
    );
    let unlinked = git(root, &["rev-parse", "HEAD"]);
    git(root, &["commit", "--allow-empty", "-q", "-m", "nonvisual delivery"]);
    let unpaired_change = git(root, &["rev-parse", "HEAD"]);
    let cas_root = root.join(".cas");
    fs::create_dir_all(&cas_root).unwrap();
    let mut config = cas::config::Config::default();
    config
        .set(
            "factory.artifacts_root",
            &root.join("artifacts").display().to_string(),
        )
        .unwrap();
    config.save(&cas_root).unwrap();
    let tasks = cas::store::open_task_store(&cas_root).unwrap();
    let mut task = cas::types::Task::new("cas-fixture".into(), "Anchored delivery".into());
    task.deliverables.factory_branch_anchor = Some(anchored);
    tasks.add(&task).unwrap();
    let mut nonvisual = cas::types::Task::new("cas-nonvisual".into(), "Nonvisual delivery".into());
    nonvisual.deliverables.factory_branch_anchor = Some(unpaired_change);
    tasks.add(&nonvisual).unwrap();
    let scoped = cas::deliverable::pairs::task_dir(&config, &cas_root, "cas-fixture");
    fs::create_dir_all(&scoped).unwrap();
    for entry in fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            fs::copy(entry.path(), scoped.join(entry.file_name())).unwrap();
        }
    }
    let output = cas_cmd(root)
        .args([
            "--json",
            "deliverable",
            "pairs",
            "--range",
            &format!("{base}..HEAD"),
        ])
        .assert()
        .code(1);
    let ranged: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(ranged["pairs"].as_array().unwrap().len(), 1, "{ranged}");
    assert_eq!(ranged["pairs"][0]["task_id"], "cas-fixture");
    assert_eq!(ranged["unlinked"], serde_json::json!([unlinked]));
    assert!(ranged["findings"].as_array().unwrap().iter().any(|finding|
        finding["code"] == "pairs-unavailable" && finding["message"].as_str().unwrap().contains("cas-nonvisual")), "{ranged}");
    let pair = &ranged["pairs"][0];
    let attachments: Vec<_> = ["before", "after"].into_iter()
        .map(|side| Path::new(pair["directory"].as_str().unwrap()).join(pair[side]["jpg"].as_str().unwrap()))
        .collect();
    assert_eq!(attachments, vec![scoped.join("roster.before.jpg"), scoped.join("roster.after.jpg")]);
    fs::write(dir.join("roster.after.jpg"), b"changed after capture").unwrap();
    let receipt = invoke();
    assert!(receipt["pairs"].as_array().unwrap().is_empty(), "{receipt}");
    assert!(
        receipt["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["code"] == "capture-digest"),
        "{receipt}"
    );
}

/// A failed serve command still tears down its whole process group and the
/// private checkout. A checkout command may modify only the cloned source.
#[test]
#[cfg(unix)]
fn deliverable_capture_timeout_reaps_servers_and_private_checkouts() {
    use std::os::unix::fs::PermissionsExt;

    let project = TempDir::new().unwrap();
    let root = project.path();
    fs::create_dir_all(root.join("docs/qa")).unwrap();
    fs::write(
        root.join("docs/qa/shots.json"),
        r#"[{"id":"goal","path":"/"}]"#,
    )
    .unwrap();
    fs::write(root.join("source.txt"), "delivered source").unwrap();
    fs::create_dir(root.join("node_modules")).unwrap();
    fs::write(root.join("serve.py"), "import os,time,pathlib,subprocess\nassert not subprocess.check_output(['git','status','--porcelain','--','node_modules'])\npathlib.Path('source.txt').write_text('private mutation')\nchild=subprocess.Popen(['sleep','60'])\npathlib.Path(os.environ['CAPTURE_TEST_PID']).write_text(str(os.getpid())+' '+str(child.pid))\ntime.sleep(60)\n").unwrap();
    fs::write(
        root.join("serve-wrapper.sh"),
        "#!/bin/sh\nprintf '%s\\n' \"$$\" > \"$CAPTURE_TEST_PID\"\nexec python3 serve.py \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(root.join("serve-wrapper.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["add", "docs", "source.txt", "serve.py", "serve-wrapper.sh"]);
    git(root, &["commit", "-q", "-m", "capture fixture"]);
    let cas_root = root.join(".cas");
    fs::create_dir_all(&cas_root).unwrap();
    fs::write(
        cas_root.join("config.toml"),
        "[qa.capture]\nserve = './serve-wrapper.sh {port}'\ntimeout_secs = 2\n",
    )
    .unwrap();
    let pid_file = root.join("started.pids");
    let output = cas_cmd(root)
        .env("CAPTURE_TEST_PID", &pid_file)
        .args([
            "--json",
            "deliverable",
            "capture",
            "--task",
            "cas-fixture",
            "--target",
            "main",
            "--dir",
        ])
        .arg(root.join("pairs"))
        .assert()
        .code(1);
    let receipt: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(receipt["pairs"], 0, "{receipt}");
    assert!(
        receipt["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "capture-timeout"),
        "{receipt}"
    );
    let timeout = receipt["findings"].as_array().unwrap().iter().find(|f| f["code"] == "capture-timeout").unwrap();
    assert!(timeout["message"].as_str().unwrap().contains("budget 2s"), "{timeout}");
    assert!(timeout["message"].as_str().unwrap().contains("elapsed"), "{timeout}");
    assert_eq!(
        fs::read_to_string(root.join("source.txt")).unwrap(),
        "delivered source"
    );
    assert_no_capture_checkouts(&cas_root);
    // The lease directory remains as reusable lock files, without held locks.
    assert_recorded_processes_gone(&pid_file);
}

/// cas-301e: on a loaded runner the budget can run out while the shot catalog
/// is still being validated, or while Git prepares the private checkout,
/// before any server starts. Either is still a capture-timeout finding in the
/// JSON receipt, never a bare error with an empty stdout.
///
/// cas-832b: after the budget, capture only kills the slow process and removes
/// the checkout. An fsync of pairs.json there once held a 2 s budget for 8.6 s,
/// so a preloaded fsync records any wait on the pairs directory.
#[test]
#[cfg(unix)]
fn deliverable_capture_budget_spent_before_serving_still_reports_a_timeout_receipt() {
    use std::os::unix::fs::PermissionsExt;
    let real_git = String::from_utf8(
        ProcessCommand::new("sh").args(["-c", "command -v git"]).output().unwrap().stdout,
    )
    .unwrap();
    #[cfg(target_os = "linux")]
    let preload = TempDir::new().unwrap();
    #[cfg(target_os = "linux")]
    {
        fs::write(
            preload.path().join("fsync.c"),
            r#"#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
int fsync(int fd) {
    char link[64], path[4096] = {0};
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    if (readlink(link, path, sizeof path - 1) > 0 && strstr(path, "/pairs/"))
        close(open(getenv("CAPTURE_TEST_FSYNC"), O_CREAT | O_WRONLY, 0600));
    return fdatasync(fd);
}
"#,
        )
        .unwrap();
        let built = ProcessCommand::new("cc")
            .current_dir(preload.path())
            .args(["-shared", "-fPIC", "-o", "fsync.so", "fsync.c"])
            .status()
            .unwrap();
        assert!(built.success());
    }
    // Each runtime is slower than the whole budget at one pre-serving stage.
    for (program, shim) in [
        ("node", "#!/bin/sh\necho $$ > \"$CAPTURE_TEST_PID\"\nexec sleep 30\n".to_string()),
        (
            "git",
            format!(
                "#!/bin/sh\n[ \"$1\" = clone ] || exec {} \"$@\"\necho $$ > \"$CAPTURE_TEST_PID\"\nexec sleep 30\n",
                real_git.trim()
            ),
        ),
    ] {
        let project = TempDir::new().unwrap();
        let root = project.path();
        fs::create_dir_all(root.join("docs/qa")).unwrap();
        fs::write(root.join("docs/qa/shots.json"), r#"[{"id":"goal","path":"/"}]"#).unwrap();
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["add", "docs"]);
        git(root, &["commit", "-q", "-m", "capture fixture"]);
        fs::create_dir_all(root.join(".cas")).unwrap();
        fs::write(
            root.join(".cas/config.toml"),
            "[qa.capture]\nserve = 'python3 -m http.server {port}'\ntimeout_secs = 2\n",
        )
        .unwrap();
        let slow = root.join(".slow-bin");
        fs::create_dir_all(&slow).unwrap();
        fs::write(slow.join(program), shim).unwrap();
        fs::set_permissions(slow.join(program), fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::join_paths(
            std::iter::once(slow)
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
        )
        .unwrap();
        let pid_file = root.join("slow.pid");
        let mut command = cas_cmd(root);
        #[cfg(target_os = "linux")]
        command
            .env("LD_PRELOAD", preload.path().join("fsync.so"))
            .env("CAPTURE_TEST_FSYNC", root.join("fsynced"));
        let output = command
            .env("PATH", path)
            .env("CAPTURE_TEST_PID", &pid_file)
            .args(["--json", "deliverable", "capture", "--task", "cas-fixture", "--target", "main", "--dir"])
            .arg(root.join("pairs"))
            .assert()
            .code(1);
        let stdout = &output.get_output().stdout;
        let receipt: Value = serde_json::from_slice(stdout).unwrap_or_else(|error| {
            panic!(
                "slow {program}: no JSON receipt ({error}); stderr: {}",
                String::from_utf8_lossy(&output.get_output().stderr)
            )
        });
        assert!(
            receipt["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["code"] == "capture-timeout"),
            "slow {program}: {receipt}"
        );
        assert_no_capture_checkouts(&root.join(".cas"));
        assert_recorded_processes_gone(&pid_file);
        assert!(!root.join("fsynced").exists(), "slow {program}: capture waited on the disk");
    }
}

/// Pulse Card's shape: DESIGN.md under apps/frontend, SCSS sources (no CSS
/// the report can inline), design-spec value keys and no local .woff2. It must
/// resolve to the project's own tokens, type and mark, never Petrastella's.
#[test]
fn deliverable_brand_resolves_pulse_card_shaped_fixture() {
    let project = TempDir::new().unwrap();
    let root = project.path();
    let app = root.join("apps/frontend");
    fs::create_dir_all(app.join("styles")).unwrap();
    fs::create_dir_all(app.join("public")).unwrap();
    fs::write(app.join("styles/theme.scss"), "$primary: #232124;\n").unwrap();
    fs::write(
        app.join("public/mark.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    )
    .unwrap();
    fs::write(
        app.join("DESIGN.md"),
        "---\nversion: alpha\nname: Pulsecard 2026\nsource:\n  - apps/frontend/styles/theme.scss\n\
         inherits: none\nbrand-mark: apps/frontend/public/mark.svg\ncolors:\n  bg: '#fffdf3'\n\
         \x20 surface: '#fffdf3'\n  line: 'rgba(35, 33, 36, 0.14)'\n  ink: '#232124'\n  ink-muted: '#6b6670'\n\
         \x20 verdict: '#ff682f'\n  action: '#232124'\ntypography:\n\
         \x20 body1: { fontFamily: Satoshi, fontSize: 1rem, fontWeight: 400 }\n\
         \x20 display: { fontFamily: Bely, fontWeight: 400 }\nrounded:\n  card: 16px\n  pill: 999px\n\
         maps:\n  bg: --pc-bg\n  action: $primary\n---\n\n# Pulsecard\n",
    )
    .unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "design"]);
    let revision = git(
        root,
        &["log", "-1", "--format=%h", "--", "apps/frontend/DESIGN.md"],
    );

    let output = cas_cmd(root)
        .args([
            "--json",
            "deliverable",
            "brand",
            "--audience",
            "customer",
            "--css-out",
            "out/brand.css",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let receipt: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(receipt["source"], "design-md-values", "{receipt}");
    assert_eq!(receipt["design"]["path"], "apps/frontend/DESIGN.md");
    assert_eq!(receipt["design"]["revision"], revision.as_str());
    assert_eq!(receipt["mark"]["path"], "apps/frontend/public/mark.svg");
    assert_eq!(receipt["findings"], Value::Array(vec![]));
    let body = &receipt["type"]["body"];
    assert_eq!(body["stack"][0], "Satoshi");
    assert_eq!(body["face"], Value::Null);
    assert_eq!(receipt["type"]["display"]["stack"][0], "Bely");
    // With no local .woff2 the receipt names the stack the text falls back to.
    assert!(
        receipt["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains(
                "no local .woff2 for Satoshi; body text falls back to: Satoshi, ui-sans-serif"
            )),
        "{receipt}"
    );
    let css = fs::read_to_string(root.join("out/brand.css")).unwrap();
    assert!(css.contains("--verdict:#ff682f"), "{css}");
    assert!(css.contains("--line:rgba(35, 33, 36, 0.14)"), "{css}");
    assert!(css.contains("--font-body:Satoshi,ui-sans-serif"), "{css}");
    assert!(css.contains("--radius-panel:16px"), "{css}");
    assert!(
        !css.contains("#F7F4EE"),
        "Petrastella default leaked: {css}"
    );
}

/// A customer deliverable never wears the bundled defaults: with no DESIGN.md
/// it exits 1 with a finding, where an internal one falls back.
#[test]
fn deliverable_brand_customer_without_design_md_is_a_finding() {
    let project = TempDir::new().unwrap();
    let assert = cas_cmd(project.path())
        .args(["--json", "deliverable", "brand", "--audience", "customer"])
        .assert()
        .code(1);
    let receipt: Value = serde_json::from_slice(&assert.get_output().stdout).unwrap();
    assert_eq!(receipt["source"], Value::Null, "{receipt}");
    assert_eq!(receipt["findings"][0]["code"], "no-design-md", "{receipt}");

    let internal = cas_cmd(project.path())
        .args(["--json", "deliverable", "brand"])
        .assert()
        .success();
    let receipt: Value = serde_json::from_slice(&internal.get_output().stdout).unwrap();
    assert_eq!(receipt["source"], "defaults", "{receipt}");
}

/// A small project whose DESIGN.md gives a customer brand, plus a draft with
/// the brand marker and relative images beside it.
fn finalize_fixture(body: &str, images: &[(&str, usize)]) -> TempDir {
    let project = TempDir::new().unwrap();
    let root = project.path();
    fs::write(
        root.join("DESIGN.md"),
        "---\nname: Northwind\ncolors:\n  bg: '#fffdf3'\n  surface: '#ffffff'\n  ink: '#232124'\n  ink-muted: '#6b6670'\n  line: '#e4e0d8'\n  verdict: '#ff682f'\n---\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("report/shots")).unwrap();
    for (name, bytes) in images {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.resize(*bytes, b'x');
        fs::write(root.join("report/shots").join(name), png).unwrap();
    }
    fs::write(
        root.join("report/draft.html"),
        format!("<!doctype html><html><head><style>/*cas:brand*/</style></head><body>{body}</body></html>"),
    )
    .unwrap();
    project
}

/// Customer hygiene refuses a ticket label that internal output may carry;
/// both runs brand and inline the draft into one file.
#[test]
fn deliverable_finalize_customer_hygiene_refuses_a_planted_ticket_label() {
    let project = finalize_fixture(
        "<h1>Round 2</h1><p>The export shipped in cas-1a2b.</p><figure><img src=\"shots/r1.png\" alt=\"Export\"></figure>",
        &[("r1.png", 2_000)],
    );
    let run = |audience: &str| {
        cas_cmd(project.path())
            .args([
                "--json",
                "deliverable",
                "finalize",
                "report/draft.html",
                "--audience",
                audience,
            ])
            .args(["--out", &format!("report/{audience}.html")])
            .assert()
    };
    let customer = run("customer").code(1);
    let receipt: Value = serde_json::from_slice(&customer.get_output().stdout).unwrap();
    assert_eq!(receipt["findings"][0]["code"], "hygiene", "{receipt}");
    let message = receipt["findings"][0]["message"].as_str().unwrap();
    assert!(message.contains("cas-1a2b"), "{message}");
    // A refused customer file never sits at the deliverable path.
    assert_eq!(receipt["html"], Value::Null, "{receipt}");
    assert!(!project.path().join("report/customer.html").exists());

    let internal = run("internal").success();
    let receipt: Value = serde_json::from_slice(&internal.get_output().stdout).unwrap();
    assert_eq!(receipt["findings"], Value::Array(vec![]), "{receipt}");
    assert_eq!(receipt["inlined"], 1);
    let html = fs::read_to_string(project.path().join("report/internal.html")).unwrap();
    assert!(
        html.contains("--verdict:#ff682f") && !html.contains("/*cas:brand*/"),
        "{html}"
    );
    assert!(html.contains("src=\"data:image/png;base64,") && !html.contains("shots/r1.png"));
}

/// Over the report image budget, the lowest-priority pair goes as a whole and
/// the receipt names it; a pair never leaves one side behind.
#[test]
fn deliverable_finalize_drops_the_lowest_priority_pair_over_budget() {
    let pair = |id: &str, priority: u8| {
        format!(
            "<p>Change {id}</p><figure class=\"captures\" data-priority=\"{priority}\">\
             <img src=\"shots/{id}.before.png\" alt=\"Before\"><img src=\"shots/{id}.after.png\" alt=\"After\"></figure>"
        )
    };
    let project = finalize_fixture(
        &(pair("a", 1) + &pair("b", 0) + &pair("c", 1)),
        &[
            ("a.before.png", 30_000),
            ("a.after.png", 30_000),
            ("b.before.png", 30_000),
            ("b.after.png", 30_000),
            ("c.before.png", 30_000),
            ("c.after.png", 30_000),
        ],
    );
    let output = cas_cmd(project.path())
        .args([
            "--json",
            "deliverable",
            "finalize",
            "report/draft.html",
            "--audience",
            "internal",
        ])
        .args(["--out", "report/final.html", "--max-images-kb", "150"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let receipt: Value = serde_json::from_slice(&output).unwrap();
    let dropped = receipt["dropped"].as_array().unwrap();
    assert_eq!(dropped.len(), 1, "{receipt}");
    assert_eq!(
        dropped[0]["refs"],
        serde_json::json!(["shots/b.before.png", "shots/b.after.png"])
    );
    let html = fs::read_to_string(project.path().join("report/final.html")).unwrap();
    assert!(
        html.contains("<p>Change b</p><div class=\"missing\">"),
        "{html}"
    );
    assert_eq!(html.matches("data:image/png;base64,").count(), 4);
}

/// The customer release-notes skeleton, shipped with its skill, finalizes for a
/// customer: the client's DESIGN.md colours, its PROFILE.md mark, its pair
/// inlined, and no internal vocabulary in the template itself.
#[test]
fn deliverable_finalize_brands_the_customer_release_notes_skeleton() {
    let skeleton = include_str!(
        "../src/builtins/skills/cas-customer-release-notes/references/notes-skeleton.html"
    );
    let project = finalize_fixture(
        "",
        &[
            ("weekly-plan.before.jpg", 3_000),
            ("weekly-plan.after.jpg", 3_000),
        ],
    );
    let root = project.path();
    fs::write(root.join("report/draft.html"), skeleton).unwrap();
    fs::create_dir_all(root.join("docs/deliverables")).unwrap();
    fs::write(
        root.join("logo.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    )
    .unwrap();
    fs::write(
        root.join("docs/deliverables/PROFILE.md"),
        "---\ncustomer: Northwind\nprepared_by: Planner team\ndesign: DESIGN.md\nmark: logo.svg\n---\n",
    )
    .unwrap();
    let output = cas_cmd(root)
        .args([
            "--json",
            "deliverable",
            "finalize",
            "report/draft.html",
            "--audience",
            "customer",
        ])
        .args(["--out", "report/notes.html"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let receipt: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(receipt["inlined"], 2, "{receipt}");
    let html = fs::read_to_string(root.join("report/notes.html")).unwrap();
    assert!(html.contains("--verdict:#ff682f"), "{html}");
    assert!(
        html.contains("<img class=\"mark\" src=\"data:image/svg+xml;base64,"),
        "{html}"
    );
}

/// cas-feature-report ships no render code: its template, filled with a
/// project's pairs, becomes a customer deliverable in that project's brand
/// through `finalize` alone.
#[test]
fn deliverable_feature_report_template_finalizes_in_the_project_brand() {
    let template = cas::builtins::BUILTIN_SKILLS
        .iter()
        .find(|b| b.path == "skills/cas-feature-report/references/report-template.html")
        .expect("feature report template ships")
        .content;
    let project = finalize_fixture("", &[]);
    let report = project.path().join("report");
    fs::write(report.join("draft.html"), template).unwrap();
    fs::create_dir_all(report.join("pairs")).unwrap();
    for view in ["saved-views", "filter-panel"] {
        for side in ["before", "after"] {
            fs::write(report.join(format!("pairs/{view}.{side}.jpg")), b"\xff\xd8\xff\xe0jpeg").unwrap();
        }
    }
    let output = cas_cmd(project.path())
        .args(["--json", "deliverable", "finalize", "report/draft.html"])
        .args(["--audience", "customer", "--out", "report/final.html"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let receipt: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(receipt["findings"], Value::Array(vec![]), "{receipt}");
    assert_eq!(receipt["inlined"], 4, "{receipt}");
    assert!(receipt["design"].as_str().unwrap().starts_with("DESIGN.md@"), "{receipt}");
    let html = fs::read_to_string(report.join("final.html")).unwrap();
    assert!(html.contains("--verdict:#ff682f"), "project brand not worn");
    assert!(
        !html.contains("/*cas:brand*/") && !html.contains("<!--cas:brand-mark-->"),
        "{html}"
    );
    assert!(!html.contains("src=\"pairs/"), "{html}");
}

/// GH #2152: a DESIGN.md whose CSS maps name a muted-text role but no
/// evidence role branded and finalized for a customer, then the close gate
/// refused the report for a missing `--evidence`. Generation and admission
/// share one role contract; an explicit map stays authoritative.
#[test]
fn deliverable_css_map_brand_declares_every_report_role_the_close_gate_requires() {
    let project = finalize_fixture("<h1 data-verdict>Ready.</h1>", &[]);
    let root = project.path();
    fs::create_dir_all(root.join("styles")).unwrap();
    fs::write(
        root.join("styles/tokens.css"),
        ":root{--nw-bg:#fffdf3;--nw-ink:#232124;--nw-muted:#6b6670;--nw-line:#e4e0d8;--nw-accent:#ff682f}\n",
    )
    .unwrap();
    let maps = "bg: \"--nw-bg\"\n  surface: \"--nw-bg\"\n  ink: \"--nw-ink\"\n  line: \"--nw-line\"\n  verdict: \"--nw-accent\"";
    for (extra, evidence) in [
        ("\n  text-muted: \"--nw-muted\"", Some("--evidence:var(--ink-muted)")),
        ("\n  text-muted: \"--nw-muted\"\n  evidence: \"--nw-accent\"", Some("--evidence:var(--nw-accent)")),
        // No evidence role and no alias for one: refused here, not at close.
        ("", None),
    ] {
        fs::write(
            root.join("DESIGN.md"),
            format!("---\nname: Northwind\nsource:\n  - styles/tokens.css\nmaps:\n  {maps}{extra}\n---\n"),
        )
        .unwrap();
        fs::remove_file(root.join("report/final.html")).ok();
        let assert = cas_cmd(root)
            .args(["--json", "deliverable", "finalize", "report/draft.html"])
            .args(["--audience", "customer", "--out", "report/final.html"])
            .assert()
            .code(if evidence.is_some() { 0 } else { 1 });
        let receipt: Value = serde_json::from_slice(&assert.get_output().stdout).unwrap();
        let Some(evidence) = evidence else {
            assert_eq!(receipt["findings"][0]["code"], "brand-roles-unresolved", "{receipt}");
            assert!(!root.join("report/final.html").exists());
            continue;
        };
        assert_eq!(receipt["findings"], Value::Array(vec![]), "{receipt}");
        let html = fs::read_to_string(root.join("report/final.html")).unwrap();
        let gate = cas::deliverable::report_quality::check(&html, None);
        assert!(!gate.iter().any(|finding| finding.code == "brand-tokens"), "{gate:?}");
        assert_eq!(html.matches("--evidence:").count(), 1, "{html}");
        assert!(html.contains(evidence), "{html}");
    }
}

/// Cross-checkout document generation resolves both repo-local `brand-guide/`
/// and an explicit private-artifact `--brand-guide <dir>` suite paired with a
/// real source checkout, records project + guide/design revisions, and renders
/// two visually distinct targets with zero bleed from the caller or defaults.
#[test]
fn deliverable_cross_checkout_brand_guide_renders_distinct_targets_and_records_revisions() {
    let sow_skeleton = include_str!(
        "../src/builtins/skills/cas-sow-delivery-report/references/report-skeleton.html"
    );
    // Caller checkout has its own unrelated DESIGN.md that must never bleed.
    let caller = TempDir::new().unwrap();
    fs::write(
        caller.path().join("DESIGN.md"),
        "---\nname: CallerOnly\ncolors:\n  bg: '#990099'\n  ink: '#111111'\n  verdict: '#990099'\n---\n",
    )
    .unwrap();

    // Target A: repo-local brand-guide/ committed inside the product repo.
    let cedar = TempDir::new().unwrap();
    fs::create_dir_all(cedar.path().join(".cas")).unwrap();
    fs::write(cedar.path().join(".cas/config.toml"), "[project]\ncanonical_id = \"cedar-ops\"\n").unwrap();
    fs::write(
        cedar.path().join("DESIGN.md"),
        "---\nname: cedar-ops\ncolors:\n  bg: '#f5efe6'\n  surface: '#ffffff'\n  ink: '#1a1f24'\n  ink-muted: '#52606d'\n  line: '#d9e2ec'\n  verdict: '#444444'\n---\n",
    )
    .unwrap();
    fs::create_dir_all(cedar.path().join("brand-guide")).unwrap();
    fs::write(cedar.path().join("brand-guide/README.md"), "# cedar-ops Brand Guide\n\nEditorial rules.\n").unwrap();
    fs::write(
        cedar.path().join("brand-guide/mark.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><rect width=\"24\" height=\"24\" fill=\"#1a4d2e\"/></svg>",
    )
    .unwrap();
    fs::write(
        cedar.path().join("brand-guide/DESIGN.md"),
        "---\nname: cedar-ops Document Brand\nproject: cedar-ops\ninherits: ../DESIGN.md\nbrand-mark: brand-guide/mark.svg\n\
         colors:\n  verdict: '#1a4d2e'\ntypography:\n  display: { fontFamily: 'Newsreader' }\n  body: { fontFamily: 'Newsreader' }\n---\n",
    )
    .unwrap();
    fs::create_dir_all(cedar.path().join("docs/sow")).unwrap();
    fs::write(
        cedar.path().join("docs/sow/DELIVERY.md"),
        "## Brand\n\n| Key | Value |\n| --- | --- |\n| `design_md` | `DESIGN.md` |\n| `logo` | `brand-guide/mark.svg` |\n",
    )
    .unwrap();
    git(cedar.path(), &["init", "-q"]);
    git(cedar.path(), &["add", "."]);
    git(cedar.path(), &["commit", "-q", "-m", "brand guide"]);
    let cedar_guide_rev = git(cedar.path(), &["log", "-1", "--format=%h", "--", "brand-guide/README.md"]);
    let cedar_design_rev = git(cedar.path(), &["log", "-1", "--format=%h", "--", "brand-guide/DESIGN.md"]);

    // Target B: real source checkout with DESIGN.md only, paired with a private
    // external --brand-guide suite (not copied into the repo).
    let cobalt = TempDir::new().unwrap();
    fs::create_dir_all(cobalt.path().join(".cas")).unwrap();
    fs::write(cobalt.path().join(".cas/config.toml"), "[project]\ncanonical_id = \"cobalt-ledger\"\n").unwrap();
    fs::write(
        cobalt.path().join("DESIGN.md"),
        "---\nname: cobalt-ledger\ncolors:\n  bg: '#f4f7fb'\n  surface: '#ffffff'\n  ink: '#1a1f24'\n  ink-muted: '#52606d'\n  line: '#d9e2ec'\n  verdict: '#444444'\n---\n",
    )
    .unwrap();
    git(cobalt.path(), &["init", "-q"]);
    git(cobalt.path(), &["add", "."]);
    git(cobalt.path(), &["commit", "-q", "-m", "product design"]);

    let private_artifacts = TempDir::new().unwrap();
    let cobalt_suite = private_artifacts.path().join("cobalt/brand-guide");
    fs::create_dir_all(&cobalt_suite).unwrap();
    fs::write(cobalt_suite.join("README.md"), "# cobalt-ledger Brand Guide\n\nCentral artifact suite.\n").unwrap();
    fs::write(
        cobalt_suite.join("mark.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><circle cx=\"12\" cy=\"12\" r=\"10\" fill=\"#0b5fff\"/></svg>",
    )
    .unwrap();
    fs::write(
        cobalt_suite.join("DESIGN.md"),
        "---\nname: cobalt-ledger Document Brand\nproject: cobalt-ledger\ninherits: ../DESIGN.md\nbrand-mark: brand-guide/mark.svg\n\
         colors:\n  verdict: '#0b5fff'\ntypography:\n  display: { fontFamily: 'IBM Plex Sans' }\n  body: { fontFamily: 'IBM Plex Sans' }\n---\n",
    )
    .unwrap();

    let draft_dir = caller.path().join("sow-draft");
    fs::create_dir_all(draft_dir.join("shots")).unwrap();
    for shot in [
        "R3-store-ranking.before.jpg",
        "R3-store-ranking.jpg",
        "R4-digest-settings.jpg",
        "R1-weekly-dashboard.jpg",
    ] {
        fs::write(draft_dir.join("shots").join(shot), b"\xff\xd8\xff\xe0jpeg").unwrap();
    }
    let draft = draft_dir.join("draft.html");
    fs::write(&draft, sow_skeleton).unwrap();

    let render = |target: &Path, suite: Option<&Path>, out_name: &str| {
        let out = draft_dir.join(out_name);
        let mut cmd = cas_cmd(caller.path());
        cmd.args(["--json", "deliverable", "finalize"])
            .arg(&draft)
            .args(["--root"])
            .arg(target)
            .args(["--audience", "customer", "--out"])
            .arg(&out);
        if let Some(guide) = suite {
            cmd.args(["--brand-guide"]).arg(guide);
        }
        let output = cmd.assert().success().get_output().stdout.clone();
        let receipt: Value = serde_json::from_slice(&output).unwrap();
        let html = fs::read_to_string(&out).unwrap();
        (receipt, html)
    };

    let (cedar_rcpt, cedar_html) = render(cedar.path(), None, "cedar-sow.html");
    let (cobalt_rcpt, cobalt_html) = render(cobalt.path(), Some(&cobalt_suite), "cobalt-sow.html");

    assert_eq!(cedar_rcpt["project"], "cedar-ops", "{cedar_rcpt}");
    assert_eq!(cedar_rcpt["guide"], format!("brand-guide/README.md@{cedar_guide_rev}"));
    assert_eq!(cedar_rcpt["design"], format!("brand-guide/DESIGN.md@{cedar_design_rev}"));
    assert_eq!(cedar_rcpt["findings"], Value::Array(vec![]));

    assert_eq!(cobalt_rcpt["project"], "cobalt-ledger", "{cobalt_rcpt}");
    assert!(
        cobalt_rcpt["guide"].as_str().unwrap().contains("cobalt/brand-guide/README.md@sha256:"),
        "{cobalt_rcpt}"
    );
    assert!(
        cobalt_rcpt["design"].as_str().unwrap().contains("cobalt/brand-guide/DESIGN.md@sha256:"),
        "{cobalt_rcpt}"
    );
    assert_eq!(cobalt_rcpt["findings"], Value::Array(vec![]));

    // Uncommitted edit to Cedar's committed brand-guide/DESIGN.md switches design provenance to a content digest.
    let cedar_design_path = cedar.path().join("brand-guide/DESIGN.md");
    let orig_cedar_design = fs::read_to_string(&cedar_design_path).unwrap();
    fs::write(&cedar_design_path, orig_cedar_design.replace("#1a4d2e", "#1e5e38")).unwrap();
    let (cedar_dirty_rcpt, _) = render(cedar.path(), None, "cedar-dirty-sow.html");
    assert!(
        cedar_dirty_rcpt["design"].as_str().unwrap().starts_with("brand-guide/DESIGN.md@sha256:"),
        "{cedar_dirty_rcpt}"
    );
    fs::write(&cedar_design_path, orig_cedar_design).unwrap();

    assert!(cedar_html.contains("--verdict:#1a4d2e") && cedar_html.contains("--bg:#f5efe6"));
    assert!(cedar_html.contains("Newsreader") && cedar_html.contains("<img class=\"mark\" src=\"data:image/svg+xml;base64,"));
    assert!(!cedar_html.contains("#0b5fff") && !cedar_html.contains("#990099") && !cedar_html.contains("#F7F4EE"));
    assert!(!cedar_html.contains("/*cas:brand*/") && !cedar_html.contains("<!--cas:brand-mark-->"));

    assert!(cobalt_html.contains("--verdict:#0b5fff") && cobalt_html.contains("--bg:#f4f7fb"));
    assert!(cobalt_html.contains("IBM Plex Sans") && cobalt_html.contains("<img class=\"mark\" src=\"data:image/svg+xml;base64,"));
    assert!(!cobalt_html.contains("#1a4d2e") && !cobalt_html.contains("#990099") && !cobalt_html.contains("#F7F4EE"));
    assert!(!cobalt_html.contains("/*cas:brand*/") && !cobalt_html.contains("<!--cas:brand-mark-->"));

    // Pairing Cedar's repo with Cobalt's suite refuses on project identity mismatch.
    let mismatch = cas_cmd(caller.path())
        .args(["--json", "deliverable", "finalize"])
        .arg(&draft)
        .args(["--root"])
        .arg(cedar.path())
        .args(["--brand-guide"])
        .arg(&cobalt_suite)
        .args(["--audience", "customer", "--out"])
        .arg(draft_dir.join("mismatch.html"))
        .assert()
        .code(1);
    let mismatch_rcpt: Value = serde_json::from_slice(&mismatch.get_output().stdout).unwrap();
    assert_eq!(mismatch_rcpt["findings"][0]["code"], "brand-guide-project-mismatch", "{mismatch_rcpt}");
    assert!(!draft_dir.join("mismatch.html").exists());
}

/// Customer deliverables refuse invalid brand-guide state and guide-managed
/// --tokens overrides without emitting CSS/HTML; a differing project DESIGN.md
/// in DELIVERY.md lets the guide win with a warning; explicit --tokens outside
/// a guide remains supported.
#[test]
fn deliverable_customer_refuses_invalid_guide_and_handles_overrides() {
    let project = finalize_fixture("<h1>Delivery</h1>", &[]);
    let root = project.path();
    let partial_tokens = root.join("partial.json");
    fs::write(&partial_tokens, r##"{"color":{"light":{"verdict":{"$value":"#123456"}}}}"##).unwrap();
    let full_tokens = root.join("full.json");
    fs::write(
        &full_tokens,
        r##"{"color":{"light":{"bg":{"$value":"#fafbfc"},"surface":{"$value":"#ffffff"},"ink":{"$value":"#102a43"},"ink-muted":{"$value":"#486581"},"line":{"$value":"#d9e2ec"},"verdict":{"$value":"#123456"}}}}"##,
    )
    .unwrap();
    let bad_css = root.join("out/refused.css");

    // 1. Outside a guide-managed repo, complete --tokens works without Petrastella defaults;
    //    partial --tokens refuses customer output with brand-roles-unresolved.
    let unguided_css = root.join("out/unguided.css");
    let unguided = cas_cmd(root)
        .args(["--json", "deliverable", "brand", "--audience", "customer", "--tokens"])
        .arg(&full_tokens)
        .args(["--css-out"])
        .arg(&unguided_css)
        .assert()
        .success();
    let receipt: Value = serde_json::from_slice(&unguided.get_output().stdout).unwrap();
    assert_eq!(receipt["source"], "tokens", "{receipt}");
    assert_eq!(receipt["findings"], Value::Array(vec![]));
    let css = fs::read_to_string(&unguided_css).unwrap();
    assert!(css.contains("--verdict:#123456") && !css.contains("#F7F4EE"), "{css}");

    let partial = cas_cmd(root)
        .args(["--json", "deliverable", "brand", "--audience", "customer", "--tokens"])
        .arg(&partial_tokens)
        .args(["--css-out"])
        .arg(&bad_css)
        .assert()
        .code(1);
    let receipt: Value = serde_json::from_slice(&partial.get_output().stdout).unwrap();
    assert_eq!(receipt["findings"][0]["code"], "brand-roles-unresolved", "{receipt}");
    assert_eq!(receipt["source"], Value::Null);
    assert!(!bad_css.exists(), "refused partial --tokens must not write --css-out");

    // 2. Empty brand-guide/README.md refuses customer output (with or without --tokens) and writes no CSS.
    fs::create_dir_all(root.join("brand-guide")).unwrap();
    fs::write(root.join("brand-guide/README.md"), "   \n").unwrap();
    let invalid = cas_cmd(root)
        .args(["--json", "deliverable", "brand", "--audience", "customer", "--css-out"])
        .arg(&bad_css)
        .assert()
        .code(1);
    let receipt: Value = serde_json::from_slice(&invalid.get_output().stdout).unwrap();
    assert_eq!(receipt["findings"][0]["code"], "brand-guide-invalid", "{receipt}");
    assert_eq!(receipt["source"], Value::Null);
    assert!(!bad_css.exists(), "refused brand must not write --css-out");

    let invalid_tok = cas_cmd(root)
        .args(["--json", "deliverable", "brand", "--audience", "customer", "--tokens"])
        .arg(&partial_tokens)
        .args(["--css-out"])
        .arg(&bad_css)
        .assert()
        .code(1);
    let receipt: Value = serde_json::from_slice(&invalid_tok.get_output().stdout).unwrap();
    let codes: Vec<&str> = receipt["findings"].as_array().unwrap().iter().filter_map(|f| f["code"].as_str()).collect();
    assert!(codes.contains(&"tokens-override-guide") && codes.contains(&"brand-guide-invalid"), "{receipt}");
    assert!(!bad_css.exists(), "invalid guide + --tokens must not write --css-out");

    // 3. Incomplete value-key brand-guide/DESIGN.md refuses customer finalize with brand-roles-unresolved.
    fs::write(root.join("brand-guide/README.md"), "# Guide\n").unwrap();
    fs::write(
        root.join("brand-guide/DESIGN.md"),
        "---\nname: IncompleteGuide\ncolors:\n  bg: '#ffffff'\n  ink: '#111111'\n  verdict: '#0055aa'\n---\n",
    )
    .unwrap();
    let incomplete = cas_cmd(root)
        .args(["--json", "deliverable", "finalize", "report/draft.html", "--audience", "customer", "--out", "report/incomplete.html"])
        .assert()
        .code(1);
    let receipt: Value = serde_json::from_slice(&incomplete.get_output().stdout).unwrap();
    assert_eq!(receipt["findings"][0]["code"], "brand-roles-unresolved", "{receipt}");
    assert!(!root.join("report/incomplete.html").exists());

    // 4. Complete standalone brand-guide/DESIGN.md with differing DELIVERY.md: guide wins + warns.
    fs::write(
        root.join("brand-guide/DESIGN.md"),
        "---\nname: StandaloneGuide\ncolors:\n  bg: '#ffffff'\n  surface: '#f8fafc'\n  ink: '#111111'\n  ink-muted: '#4b5563'\n  line: '#d1d5db'\n  verdict: '#0055aa'\n---\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("docs/sow")).unwrap();
    fs::write(
        root.join("docs/sow/DELIVERY.md"),
        "## Brand\n\n| Key | Value |\n| --- | --- |\n| `design_md` | `DESIGN.md` |\n",
    )
    .unwrap();
    let guide_wins = cas_cmd(root)
        .args(["--json", "deliverable", "finalize", "report/draft.html", "--audience", "customer", "--out", "report/guided.html"])
        .assert()
        .success();
    let receipt: Value = serde_json::from_slice(&guide_wins.get_output().stdout).unwrap();
    assert_eq!(receipt["findings"], Value::Array(vec![]), "{receipt}");
    assert!(
        receipt["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("differs from resolved brand-guide/DESIGN.md")),
        "{receipt}"
    );
    let html = fs::read_to_string(root.join("report/guided.html")).unwrap();
    assert!(html.contains("--verdict:#0055aa"), "{html}");

    // 5. With a guide, explicit --tokens refuses customer and warns internal.
    let cust_tok = cas_cmd(root)
        .args(["--json", "deliverable", "brand", "--audience", "customer", "--tokens"])
        .arg(&full_tokens)
        .args(["--css-out"])
        .arg(&bad_css)
        .assert()
        .code(1);
    let receipt: Value = serde_json::from_slice(&cust_tok.get_output().stdout).unwrap();
    assert_eq!(receipt["findings"][0]["code"], "tokens-override-guide", "{receipt}");
    assert!(!bad_css.exists());

    let int_tok = cas_cmd(root)
        .args(["--json", "deliverable", "brand", "--audience", "internal", "--tokens"])
        .arg(&partial_tokens)
        .assert()
        .success();
    let receipt: Value = serde_json::from_slice(&int_tok.get_output().stdout).unwrap();
    assert_eq!(receipt["source"], "tokens", "{receipt}");
    assert_eq!(receipt["guide"]["path"], "brand-guide/README.md");
    assert!(
        receipt["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("--tokens overrides")),
        "{receipt}"
    );

    fs::remove_dir_all(root.join("brand-guide")).unwrap();
    fs::remove_dir_all(root.join("docs")).unwrap();
    let bad_rgb_tokens = root.join("bad-rgb.json");
    fs::write(
        &bad_rgb_tokens,
        r##"{"color":{"light":{"bg":{"$value":"#fafbfc"},"surface":{"$value":"#ffffff"},"ink":{"$value":"#102a43"},"ink-muted":{"$value":"#486581"},"line":{"$value":"#d9e2ec"},"verdict":{"$value":"rgb(12,34)"}}}}"##,
    )
    .unwrap();
    cas_cmd(root)
        .args(["--json", "deliverable", "brand", "--audience", "customer", "--tokens"])
        .arg(&bad_rgb_tokens)
        .args(["--css-out"])
        .arg(&bad_css)
        .assert()
        .failure();
    assert!(!bad_css.exists(), "invalid rgb arity must not write --css-out");

    fs::create_dir_all(root.join("styles")).unwrap();
    fs::write(
        root.join("styles/tokens.css"),
        "@media not (prefers-color-scheme: dark){:root{--p-bg:#faf9f6;--p-surface:#ffffff;--p-ink:#1d2428;--p-muted:#5c6870;--p-line:#dde3e6;--p-accent:#336699}}\n\
         @media (prefers-color-scheme: dark){:root{--p-bg:#0d0f14;--p-accent:#8ab4ff}}\n",
    )
    .unwrap();
    fs::write(
        root.join("DESIGN.md"),
        "---\nname: NegatedDark\nsource:\n  - styles/tokens.css\nmaps:\n  bg: \"--p-bg\"\n  surface: \"--p-surface\"\n  ink: \"--p-ink\"\n  ink-muted: \"--p-muted\"\n  line: \"--p-line\"\n  verdict: \"--p-accent\"\n---\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("brand-guide")).unwrap();
    fs::write(root.join("brand-guide/README.md"), "# Guide\n").unwrap();
    fs::write(
        root.join("brand-guide/DESIGN.md"),
        "---\nname: NegatedDark Docs\ninherits: ../DESIGN.md\ncolors:\n  verdict: '#1a4d2e'\n---\n",
    )
    .unwrap();
    let negated_out = root.join("report/negated-dark.html");
    let negated = cas_cmd(root)
        .args(["--json", "deliverable", "finalize", "report/draft.html", "--audience", "customer", "--out"])
        .arg(&negated_out)
        .assert()
        .success();
    let receipt: Value = serde_json::from_slice(&negated.get_output().stdout).unwrap();
    assert_eq!(receipt["findings"], Value::Array(vec![]), "{receipt}");
    let html = fs::read_to_string(&negated_out).unwrap();
    assert!(html.contains("--p-bg:#faf9f6") && html.contains("--verdict:#1a4d2e") && !html.contains("#0d0f14"), "{html}");

    fs::write(
        root.join("styles/tokens.css"),
        ":root{--p-bg:#faf9f6;--p-surface:#ffffff;--p-ink:#1d2428;--p-muted:#5c6870;--p-line:#dde3e6}\n",
    )
    .unwrap();
    fs::write(
        root.join("brand-guide/DESIGN.md"),
        "---\nname: UnbackedGuide\ninherits: ../DESIGN.md\ntypography:\n  display: { fontFamily: Newsreader }\n---\n",
    )
    .unwrap();
    let unbacked_out = root.join("report/unbacked.html");
    let unbacked = cas_cmd(root)
        .args(["--json", "deliverable", "finalize", "report/draft.html", "--audience", "customer", "--out"])
        .arg(&unbacked_out)
        .assert()
        .code(1);
    let receipt: Value = serde_json::from_slice(&unbacked.get_output().stdout).unwrap();
    assert_eq!(receipt["findings"][0]["code"], "brand-roles-unresolved", "{receipt}");
    assert!(!unbacked_out.exists(), "unbacked CSS mapping must not write customer HTML");
}
