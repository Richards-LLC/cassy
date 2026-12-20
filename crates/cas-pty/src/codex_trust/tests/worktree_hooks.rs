use super::*;

const CURRENT_HOOKS: &str = r#"{"hooks":{
  "PostToolUse":[{"matcher":"^Bash$","hooks":[{"type":"command","command":"cas hook PostToolUse","timeout":3}]}],
  "PreToolUse":[{"matcher":"^(Bash|apply_patch)$","hooks":[{"type":"command","command":"CAS_HOOK_HARNESS=codex cas hook PreToolUse","timeout":120}]}]
}}"#;

/// A main checkout plus a linked worktree, each with the given hooks.json.
fn linked_pair(dir: &TempDir, main_hooks: &str, own_hooks: &str) -> (PathBuf, PathBuf) {
    let main = dir.join("main");
    let linked = dir.join("linked");
    std::fs::create_dir_all(main.join(".git/worktrees/w")).unwrap();
    std::fs::write(main.join(".git/worktrees/w/commondir"), "../..\n").unwrap();
    std::fs::create_dir_all(linked.join(".codex")).unwrap();
    std::fs::write(
        linked.join(".git"),
        format!("gitdir: {}\n", main.join(".git/worktrees/w").display()),
    )
    .unwrap();
    std::fs::create_dir_all(main.join(".codex")).unwrap();
    std::fs::write(main.join(".codex/hooks.json"), main_hooks).unwrap();
    std::fs::write(linked.join(".codex/hooks.json"), own_hooks).unwrap();
    (main, linked)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=cas",
            "-c",
            "user.email=cas@example.invalid",
        ])
        .args(["-c", "commit.gpgsign=false"])
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn commit_hooks(checkout: &Path, hooks: &str) {
    std::fs::create_dir_all(checkout.join(".codex")).unwrap();
    std::fs::write(checkout.join(".codex/hooks.json"), hooks).unwrap();
    git(checkout, &["add", ".codex/hooks.json"]);
    git(checkout, &["commit", "-q", "-m", "hooks"]);
}

fn real_main(dir: &TempDir, name: &str, hooks: &str) -> PathBuf {
    let origin = dir.join("origin.git");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "--bare", "-b", "main"]);
    let main = dir.join(name);
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    commit_hooks(&main, hooks);
    git(
        &main,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&main, &["push", "-q", "-u", "origin", "main"]);
    main
}

fn publish_hooks(dir: &TempDir, main: &Path, hooks: &str) {
    let other = dir.join("other");
    git(
        &dir.0,
        &[
            "clone",
            "-q",
            dir.join("origin.git").to_str().unwrap(),
            "other",
        ],
    );
    commit_hooks(&other, hooks);
    git(&other, &["push", "-q", "origin", "main"]);
    git(main, &["fetch", "-q"]);
}

fn add_worker(main: &Path, linked: &Path, start: &str) {
    git(
        main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "factory/w",
            linked.to_str().unwrap(),
            start,
        ],
    );
}

fn printed_commands(message: &str) -> Vec<&str> {
    message
        .split('`')
        .filter(|part| part.starts_with("git -C "))
        .collect()
}

#[test]
fn hooks_divergence_refusal_prints_only_a_recovery_that_clears_it_gh_2589() {
    let epic = CURRENT_HOOKS.replace("\"^Bash$\"", "\"^Bash$|^mcp__cs__\"");
    let stale = CURRENT_HOOKS.replace("\"timeout\":120", "\"timeout\":3");
    for scenario in ["epic", "behind", "edited"] {
        let dir = TempDir::new();
        let main = real_main(&dir, "main", CURRENT_HOOKS);
        let linked = dir.join("linked");
        match scenario {
            "epic" => {
                add_worker(&main, &linked, "main");
                commit_hooks(&linked, &epic);
            }
            "behind" => {
                publish_hooks(&dir, &main, &epic);
                add_worker(&main, &linked, "origin/main");
            }
            _ => {
                add_worker(&main, &linked, "main");
                std::fs::write(main.join(".codex/hooks.json"), &stale).unwrap();
            }
        }
        let config_path = dir.join("config.toml");
        let message = prepare_codex_project_hooks_in(&config_path, &linked, &legacy())
            .unwrap_err()
            .to_string();
        assert!(
            message.starts_with("codex_main_checkout_hooks_stale: "),
            "{scenario}: {message}"
        );
        let commands = printed_commands(&message);
        if scenario == "epic" {
            assert!(commands.is_empty(), "{message}");
            for args in [["pull"].as_slice(), &["checkout", ".codex/hooks.json"]] {
                git(&main, args);
                assert!(
                    prepare_codex_project_hooks_in(&config_path, &linked, &legacy()).is_err()
                );
            }
            git(&main, &["merge", "-q", "--ff-only", "factory/w"]);
        } else {
            assert_eq!(commands.len(), 1, "{scenario}: {message}");
            let status = std::process::Command::new("sh")
                .args(["-c", commands[0]])
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .status()
                .unwrap();
            assert!(status.success(), "{scenario}: {}", commands[0]);
        }
        prepare_codex_project_hooks_in(&config_path, &linked, &legacy())
            .unwrap_or_else(|error| panic!("{scenario}: recovery did not clear: {error}"));
    }
}

#[test]
fn linked_worktree_trusts_the_main_checkout_hooks_codex_0_162_loads() {
    // cas-4984: codex-cli 0.162.1 `hooks/list` for a linked worktree cwd
    // listed only `<main checkout>/.codex/hooks.json`, with these hashes.
    let dir = TempDir::new();
    let (main, linked) = linked_pair(&dir, CURRENT_HOOKS, CURRENT_HOOKS);
    let main_hooks = main.join(".codex/hooks.json");
    let config_path = dir.join("config.toml");
    prepare_codex_project_hooks_in(&config_path, &linked, &legacy()).unwrap();
    assert_eq!(std::fs::read_to_string(&main_hooks).unwrap(), CURRENT_HOOKS);
    let config: toml::Value =
        toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    let trusted = |event: &str| {
        config["hooks"]["state"][format!("{}:{event}:0:0", main_hooks.display()).as_str()]
            ["trusted_hash"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        trusted("pre_tool_use"),
        "sha256:06a6a2b38e68da7193b1f3d10f21ca73dde9bc974cd5020e0164fd23d5af0253"
    );
    assert_eq!(
        trusted("post_tool_use"),
        "sha256:94c125201a0019ec158d7abb96cd3fc0d8282bb499aa506f202ce794748cdb2b"
    );

    // Identical tracked files stay current even when the worker needs a
    // local timeout upgrade. Trust the unchanged main file as it stands.
    let short_budget = CURRENT_HOOKS.replace("\"timeout\":120", "\"timeout\":3");
    std::fs::write(&main_hooks, &short_budget).unwrap();
    let own_hooks = linked.join(".codex/hooks.json");
    std::fs::write(&own_hooks, &short_budget).unwrap();
    prepare_codex_project_hooks_in(&config_path, &linked, &legacy()).unwrap();
    assert_eq!(std::fs::read_to_string(&main_hooks).unwrap(), short_budget);
    let own: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&own_hooks).unwrap()).unwrap();
    assert_eq!(own["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"], 120);
    let config = std::fs::read_to_string(&config_path).unwrap();
    for path in [&main_hooks, &own_hooks] {
        for entry in cas_hook_trust_entries(path, &legacy()).unwrap() {
            assert!(hook_state_is_trusted(&config, &entry).unwrap());
        }
    }

    // cas-6591: an unparseable main-checkout file is a named failure.
    std::fs::write(&main_hooks, "{ not json").unwrap();
    let message = prepare_codex_project_hooks_in(&config_path, &linked, &legacy())
        .unwrap_err()
        .to_string();
    assert!(
        message.starts_with("codex_hooks_json_invalid: "),
        "{message}"
    );
    assert!(
        message.contains(&main_hooks.display().to_string()),
        "{message}"
    );
}

#[test]
fn stale_main_checkout_hooks_fail_the_spawn_untrusted_and_unrewritten() {
    // cas-6591: observed with codex-cli 0.162.1 hooks/list, a main checkout
    // with the older body (PreToolUse `^Bash$`, timeout 3) trusted as it
    // stands runs that stale guard for the linked worker. Refuse it instead.
    let stale = CURRENT_HOOKS
        .replace("^(Bash|apply_patch)$", "^Bash$")
        .replace("\"timeout\":120", "\"timeout\":3");
    let dir = TempDir::new();
    let main = real_main(
        &dir,
        "main 'quote' {a,b}!e $(touch${IFS}SUBSTITUTED)",
        &stale,
    );
    publish_hooks(&dir, &main, CURRENT_HOOKS);
    let linked = dir.join("linked");
    add_worker(&main, &linked, "origin/main");
    let edited = format!("{stale}\n");
    std::fs::write(main.join(".codex/hooks.json"), &edited).unwrap();
    let main_hooks = main.join(".codex/hooks.json");
    let config_path = dir.join("config.toml");
    let message = prepare_codex_project_hooks_in(&config_path, &linked, &legacy())
        .unwrap_err()
        .to_string();
    assert!(
        message.starts_with("codex_main_checkout_hooks_stale: "),
        "{message}"
    );
    assert!(
        message.contains(&main_hooks.display().to_string()),
        "{message}"
    );
    // Exercise both printed alternatives in interactive Bash with history
    // expansion enabled. Git is the subprocess boundary, not a parser fake.
    let commands = printed_commands(&message);
    assert_eq!(commands.len(), 2, "{message}");
    for (command, tail) in commands
        .iter()
        .zip([vec!["checkout", "--", ".codex/hooks.json"], vec!["pull"]])
    {
        use std::io::Write;
        let mut shell = std::process::Command::new("bash")
            .args(["--noprofile", "--norc", "-i"])
            .env("HISTFILE", "/dev/null")
            .env("PS1", "")
            .current_dir(&dir.0)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(shell.stdin.take().unwrap(),
                "set -H\nhistory -s 'echo history-expanded'\ngit() {{ printf '%s\\0' \"$@\"; }}\n{command}\nexit $?").unwrap();
        let output = shell.wait_with_output().unwrap();
        let args: Vec<_> = output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .collect();
        let main_text = main.to_str().unwrap();
        let mut expected = vec![b"-C".as_slice(), main_text.as_bytes()];
        expected.extend(tail.iter().map(|arg| arg.as_bytes()));
        assert!(
            output.status.success(),
            "printed remedy failed: {command}: {output:?}"
        );
        assert_eq!(args, expected, "printed remedy changed argv: {command}");
    }
    assert!(
        !dir.join("SUBSTITUTED").exists(),
        "a printed remedy ran path substitution"
    );
    assert_eq!(std::fs::read_to_string(&main_hooks).unwrap(), edited);
    let config = std::fs::read_to_string(&config_path).unwrap_or_default();
    assert!(
        !config.contains(&main_hooks.display().to_string()),
        "{config}"
    );

    // A malformed CAS definition must identify its cause, rather than
    // prescribing a checkout update for an ordinary stale body.
    let mut broken: serde_json::Value = serde_json::from_str(CURRENT_HOOKS).unwrap();
    broken["hooks"]
        .as_object_mut()
        .unwrap()
        .remove("PostToolUse");
    let broken = serde_json::to_string(&broken).unwrap();
    std::fs::write(&main_hooks, &broken).unwrap();
    let error = prepare_codex_project_hooks_in(&config_path, &linked, &legacy()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    let message = error.to_string();
    assert!(message.starts_with("codex_hooks_invalid: "), "{message}");
    assert!(
        message.contains(&main_hooks.display().to_string()),
        "{message}"
    );
    assert_eq!(std::fs::read_to_string(&main_hooks).unwrap(), broken);
    let config = std::fs::read_to_string(&config_path).unwrap_or_default();
    assert!(
        !config.contains(&main_hooks.display().to_string()),
        "{config}"
    );

    // cas-4e22: quoted paths can still inject controls or reorder the
    // diagnostic. Refuse a pasteable command rather than change its argv.
    let mut previous_main = main;
    for (suffix, visible, prefix) in [
        ("\u{85}\u{202e}", "\\u{85}\\u{202e}", "codex_hooks_invalid:"),
        ("\u{202e}", "\\u{202e}", "codex_main_checkout_hooks_stale:"),
        ("\u{2028}", "\\u{2028}", "codex_main_checkout_hooks_stale:"),
        ("\u{200b}", "\\u{200b}", "codex_main_checkout_hooks_stale:"),
    ] {
        let unsafe_main = dir.join(&format!("main{suffix}folder"));
        std::fs::rename(&previous_main, &unsafe_main).unwrap();
        std::fs::write(unsafe_main.join(".codex/hooks.json"), &stale).unwrap();
        std::fs::write(
            linked.join(".git"),
            format!(
                "gitdir: {}\n",
                unsafe_main.join(".git/worktrees/linked").display()
            ),
        )
        .unwrap();
        let message = prepare_codex_project_hooks_in(&config_path, &linked, &legacy())
            .unwrap_err()
            .to_string();
        assert!(message.starts_with(prefix), "{message:?}");
        assert!(
            message.contains(&format!("main{visible}folder")),
            "{message:?}"
        );
        assert!(!message.contains(['\u{85}', '\u{202e}']), "{message:?}");
        if prefix == "codex_main_checkout_hooks_stale:" {
        }
        assert!(!message.contains("`git -C "), "{message:?}");
        // pin: refusing an unsafe remedy must leave the tracked hook bytes intact.
        assert_eq!(
            std::fs::read_to_string(unsafe_main.join(".codex/hooks.json")).unwrap(),
            stale
        );
        // cas-98f9: nested trust errors and malformed JSON must not
        // reintroduce the raw path after an escaped outer label.
        let unsafe_hooks = unsafe_main.join(".codex/hooks.json");
        for contents in [&broken, "{invalid JSON"] {
            std::fs::write(&unsafe_hooks, contents).unwrap();
            let message = prepare_codex_project_hooks_in(&config_path, &linked, &legacy())
                .unwrap_err()
                .to_string();
            assert!(
                message.contains(&format!("main{visible}folder")),
                "{message:?}"
            );
            assert!(
                !message.contains(['\u{85}', '\u{202e}', '\u{2028}', '\u{200b}']),
                "{message:?}"
            );
            assert_eq!(std::fs::read_to_string(&unsafe_hooks).unwrap(), contents);
        }
        previous_main = unsafe_main;
    }
}
