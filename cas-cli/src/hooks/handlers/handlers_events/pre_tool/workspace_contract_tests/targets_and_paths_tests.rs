use super::*;
use crate::test_env_guard::TestEnvGuard;

#[test]
fn quoted_read_only_regex_keeps_shell_boundaries_gh_1583() {
    let command = r#"rg -n "name=\"content\"|:label=.*content|Content'|Content\"|tour" app/page.vue app/components/IdeaUnified* | head -65; ps -p 12345 -o pid=,etime=,stat=; tail -4 /task-artifacts/read-only.log; grep -E "item=\"value\"|=>" app/data.log"#;
    let cwd = Path::new("/fixture/worktree");
    let effects = shell_effects::collect(command, cwd).expect("read-only regex must resolve");
    assert!(effects.writes.is_empty() && effects.edits.is_empty() && effects.deletes.is_empty());
    let effects = shell_effects::collect(&format!("{command}; printf x > /outside/file"), cwd)
        .expect("a following write must still resolve");
    assert!(effects.writes.iter().any(|(path, _)| path == "/outside/file"));
}

/// The three ordinary-worker allow-to-deny flips in the 200-call replay,
/// with only the artifact namespace/cwd mapped into a hermetic project.
#[test]
fn cas_e460_literal_shell_bodies_keep_status_pid_and_read_only_monitor_commands() {
    let mut env = TestEnvGuard::temp_home();
    let project = env.home().join("project");
    let root = crate::store::init_cas_dir(&project).unwrap();
    let worktree = root.join("worktrees/worker-e460");
    let artifacts = crate::config::resolved_factory_artifact_paths(&root, None).project_root;
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(artifacts.join("cas-426f")).unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "worker-e460");
    env.set("CAS_CLONE_PATH", &worktree);
    env.remove("CDPATH");
    let artifacts = artifacts.display();
    let commands = [
        format!(r#"mkdir -p {artifacts}/cas-426f; nohup bash -c 'scripts/release.sh; rc=$?; printf "\nRELEASE_EXIT=%s\n" "$rc"; exit "$rc"' > {artifacts}/cas-426f/release.log 2>&1 < /dev/null & echo $! > {artifacts}/cas-426f/release.pid"#),
        format!(r#"bash -c 'printf "%s\n" "$$" > {artifacts}/cas-426f/release.pid; scripts/release.sh > {artifacts}/cas-426f/release.log 2>&1; rc=$?; printf "\nRELEASE_EXIT=%s\n" "$rc" >> {artifacts}/cas-426f/release.log; exit "$rc"'"#),
        r#"timeout 590 bash -c 'while [ $(grep -c "Summary \[" target/w58r2.log) -lt 2 ]; do sleep 10; done'; grep -E "FAIL|Summary|SIGABRT|TIMEOUT" target/w58r2.log; grep -c PASS target/w58r2.log"#.to_string(),
        r#"sh -c 'printf "%s\n" "$?"'"#.to_string(),
        format!(r#"false > {artifacts}/cas-426f/guard.log 2>&1; result=$?; printf '%s\n' "$result" > {artifacts}/cas-426f/guard.exit; test "$result" -eq 1"#),
    ];
    let mut mismatches = Vec::new();
    for command in commands {
        let input = HookInput { hook_event_name: "PreToolUse".into(),
            agent_role: Some("worker".into()), ..bash_input(&command, &worktree) };
        let output = handle_pre_tool_use(&input, Some(&root)).unwrap();
        let value = serde_json::to_value(output).unwrap();
        if value["hookSpecificOutput"]["permissionDecision"] != "allow" {
            mismatches.push(format!("{command}: {value}"));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

#[test]
fn process_substitution_is_visible_to_each_pre_tool_guard() {
    let mut env = TestEnvGuard::temp_home();
    let worktree = env.home().join("project");
    let root = crate::store::init_cas_dir(&worktree).unwrap();
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_CLONE_PATH", &worktree);

    let decide = |command| {
        let input = HookInput {
            hook_event_name: "PreToolUse".into(),
            agent_role: Some("worker".into()),
            ..bash_input(command, &worktree)
        };
        let output = handle_pre_tool_use(&input, Some(&root)).unwrap();
        serde_json::to_value(output).unwrap()["hookSpecificOutput"].clone()
    };
    let comparison = decide("cmp - file < <(git show HEAD:file)");
    assert_ne!(comparison["permissionDecision"], "deny");
    let signal = decide("xargs kill < <(pgrep -f x)");
    assert_eq!(signal["permissionDecision"], "deny");
    let reason = signal["permissionDecisionReason"].as_str().unwrap();
    assert_eq!(crate::gates::codes_in(reason), ["H-16"]);
}

#[test]
fn cas_e460_real_pre_tool_resolves_effective_cwd_and_nested_shell_writes() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_H29_PSQL", "/usr/bin/psql");
    let project = env.home().join("project");
    let cas_root = crate::store::init_cas_dir(&project).unwrap();
    let worktree = cas_root.join("worktrees/worker-e460");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    std::fs::create_dir_all(cas_root.join("operator")).unwrap();
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD", "CAS_ROOT", "CDPATH"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "cas-e460");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_AGENT_NAME", "worker-e460");
    env.set("CAS_CLONE_PATH", &worktree);
    let mut mismatches = Vec::new();
    for (command, denied) in [
        ("cd ../../operator && printf x > write-policy.toml", true),
        ("cd ../.. && printf x > config.toml", true),
        ("sh -c 'printf x > ../../operator/write-policy.toml'", true),
        ("bash -c 'cd ../.. && printf x > config.toml'", true),
        ("(cd ../.. && printf x > config.toml)", true),
        ("cd \"$UNKNOWN_CWD\" && printf x > file.txt", true),
        ("cd \"$LATER_CWD\"; LATER_CWD=src; printf x > file.txt", true),
        ("D=../..; cd \"$D\"; D=src; printf x > config.toml", true),
        ("{ cd ../..; }; printf x > config.toml", true),
        ("D=../..; false && D=src; cd \"$D\" && printf x > config.toml", true),
        ("false && D=src; cd \"$D\" && printf x > file.txt", true),
        ("CDPATH=../..; cd operator && printf x > write-policy.toml", true),
        ("CDPATH=../.. cd operator && printf x > write-policy.toml", true),
        ("sh -c 'cd && printf x > new.rs'; HOME=src", true),
        ("CDPATH=../..; cd ./src && printf x > new.rs", false),
        ("sh -c \"$UNKNOWN_SCRIPT\"", true),
        ("sh -c '$UNKNOWN_SCRIPT'", true),
        ("sh -c '$(printf touch) src/new.rs'", true),
        ("sh -c 'cd $(printf src) && printf x > new.rs'", true),
        ("sh -c 'printf x > \"$(printf src/new.rs)\"'", true),
        ("sh -c \"printf x $UNKNOWN_SCRIPT\"", true),
        ("sh -c 'printf \"%s\" \"$(cat src/new.rs)\"'", false),
        ("sh -c 'printf \"%s\" \"$(touch ../../config.toml)\"'", true),
        // cas-74b2: nested double quotes belong to the substitution's
        // shell, including parentheses that are merely filename data.
        (r#"printf '%s\n' "$(cat "status).txt")""#, false),
        (r#"printf '%s\n' "$(printf x > "../../outside).txt")""#, true),
        (r#"for file in "$(cat "status).txt")"; do cat "$file"; done"#, false),
        (r#"for file in "$(cat "status).txt")"; do rm ../../config.toml; done"#, true),
        (r#"while [ "$(cat "status).txt")" = waiting ]; do cat status.txt; done"#, false),
        (r#"while [ "$(cat "status).txt")" = waiting ]; do git -C ../.. push origin main; done"#, true),
        (r#"printf '%s\n' "$(cat"#, true),
        // cas-9623: a quoted cat heredoc is literal argument data. Its
        // quotes, substitutions and parentheses must not become syntax.
        ("gh issue comment 1290 --body \"$(cat <<'EOF'\nIt's done: $(touch /etc/cas-literal) (\nEOF\n)\"", false),
        ("gh issue comment 1290 --body \"$(cat <<\"EOF\"\nIt's done\nEOF\n)\"", false),
        ("gh issue comment 1290 --body \"$(cat <<'EOF'\ntext\nEOF\n)\" > ../../ordinary-data.txt", true),
        ("gh issue comment 1290 --body \"$(cat > ../../ordinary-data.txt <<'EOF'\nIt's done\nEOF\n)\"", true),
        ("gh issue comment 1290 --body \"$(cat <<EOF\n$(touch ../../ordinary-data.txt)\nEOF\n)\"", true),
        ("bash -c \"$(cat <<'EOF'\ntouch ../../ordinary-data.txt\nEOF\n)\"", true),
        ("sh -c \"printf '%s' $?\"", false),
        ("B=$PWD/target/debug/cas; $B --version", false),
        ("R='env -i PATH=/usr/bin /bin/true'; $R", false),
        ("kill $(cat target/a.pid) $(cat target/b.pid)", false),
        ("echo $(cat src/new.rs) touch ../../ordinary-data.txt", false),
        ("echo $(touch ../../config.toml) data", true),
        ("C=touch; $C ../../config.toml", true),
        ("C=touch; sh -c '$C ../../config.toml'", true),
        ("CMD=$UNKNOWN; $CMD", true),
        ("PSQL=/usr/bin/psql; \"$PSQL\" --version", false),
        ("\"${CAS_H29_PSQL}\" --version", false),
        ("CAS_H29_PSQL=touch; \"$CAS_H29_PSQL\" ../../config.toml", true),
        ("cmp file <(git show HEAD:file)", false),
        ("cmp - file < <(printf x > ../../ordinary-data.txt)", true),
        ("sh -c '$UNKNOWN/tool src/new.rs'", true),
        ("cd src && printf x > new.rs", false),
        ("D=src; cd \"$D\" && printf x > new.rs", false),
        ("cd ../.. && cd worktrees/worker-e460 && printf x > local.rs", false),
        ("cd ../.. && cd worktrees/worker-e460; printf x > config.toml", true),
        ("cd src && printf x > ../../../operator/write-policy.toml", true),
        ("cd src; cd ../../..; printf x > config.toml", true),
        ("cd ../.. || printf x > config.toml", true),
        ("if true; then cd ../..; fi; printf x > config.toml", true),
        ("(cd ../..); printf x > config.toml", false),
        ("sh -c 'cd ../..'; printf x > config.toml", false),
        ("cd src && sh -c 'printf x > ../../../config.toml'", true),
        ("sh -c 'bash -c \"printf x > ../../config.toml\"'", true),
        ("sh -c 'rm ../../config.toml'", true),
        ("cd ../.. && sed -i 's/a/b/' config.toml", true),
        ("cd src && ln -s ../../../operator op", true),
        ("cd src && ln -s . local && printf x > local/new.rs", false),
        ("cd src && python3 - <<'PY'\nopen('../../../config.toml','w').write('x')\nPY", true),
        ("cd src && python3 - <<'PY'\nopen('new.rs','w').write('x')\nPY", false),
        // cas-707a2: a relative read from an unknown directory may be a
        // credential read, which the credential gate refuses.
        ("cd \"$UNKNOWN_CWD\" && git status", false),
        ("sh -c 'printf x > src/new.rs'", false),
        // GH #2497, #2458, #2479: background payloads with positional
        // parameters and redirected output stay in the worktree.
        ("A=src; setsid bash -c 'pnpm typecheck > \"$1/typecheck.log\" 2>&1' bash \"$A\" < /dev/null & tail -n 2 \"$A/test.log\"", false),
        ("A=src; nohup bash -c 'pnpm typecheck; printf \"exit=%s\\n\" \"$?\"' > \"$A/typecheck.log\" 2>&1 < /dev/null &", false),
        ("bash -c 'printf x > \"$1\"' bash ../../config.toml", true),
        ("bash -c 'shift; printf x > \"$1\"' bash src/new.rs ../../config.toml", true),
        ("bash -c 'f() { printf x > \"$1\"; }; f ../../config.toml' bash src/new.rs", true),
        // A child shell receives exported variables only.
        ("W=$PWD; bash -c 'printf x > \"$W/etc-cas-e460\"'", true),
        ("export W=$PWD; bash -c 'printf x > \"$W/src/new.rs\"'", false),
        // GH #2473, #2512: `cd \"$OLDPWD\"` and `cd -` return; `pushd` moves.
        ("cd ../.. && cat config.toml && cd \"$OLDPWD\" && printf x > src/new.rs", false),
        ("cd ../.. && cat config.toml && cd - >/dev/null && printf x > src/new.rs", false),
        ("cd /nonexistent && true; cd - >/dev/null && printf x > .bashrc", true),
        ("pushd ../.. >/dev/null && printf x > config.toml", true),
        ("eval -- 'cd ../..'; printf x > config.toml", true),
        // GH #1866, #2547: numeric counters and clock arithmetic are inert.
        ("missing=0; for p in src/a src/b; do [ -f \"$p\" ] || missing=$((missing+1)); done; printf '%s\\n' \"$missing\" > src/missing.txt", false),
        ("until_timer=$((900 - $(date +%s) % 900)); printf '%s\\n' \"$until_timer\" > src/timer.txt", false),
        ("n=$(cat src/n); printf '%s' $((n+1))", true),
        ("n=0; read n < src/n; printf '%s' $((n+1))", true),
        // GH #2491: array words are data and bind their elements.
        ("a=(src/*); ls -l \"${a[0]}\"", false),
        ("a=(../../config.toml); printf x > \"${a[0]}\"", true),
        ("(cd src && printf x > new.rs); printf x > local.rs", false),
        ("cd ../.. && cat config.toml", false),
    ] {
        let input = HookInput { hook_event_name: "PreToolUse".to_string(),
            agent_role: Some("worker".to_string()), ..bash_input(command, &worktree) };
        let output = handle_pre_tool_use(&input, Some(&cas_root)).unwrap();
        let value = serde_json::to_value(output).unwrap();
        let decision = value["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("");
        if (decision == "deny") != denied {
            mismatches.push(format!("{command}: expected denied={denied}, got {value}"));
        }
        if command == "cmp - file < <(printf x > ../../ordinary-data.txt)"
            && !value["hookSpecificOutput"]["permissionDecisionReason"].as_str()
                .is_some_and(|reason| crate::gates::codes_in(reason).contains(&"H-29"))
        {
            mismatches.push(format!("{command}: expected H-29, got {value}"));
        }
        if command == r#"printf '%s\n' "$(cat"#
            && !value["hookSpecificOutput"]["permissionDecisionReason"].as_str()
                .is_some_and(|reason| crate::gates::codes_in(reason).contains(&"H-29")
                    && reason.contains("an unresolved shell payload"))
        {
            mismatches.push(format!("malformed substitution needs a resolution reason: {value}"));
        }
        if command.starts_with("gh issue comment") && denied
            && value["hookSpecificOutput"]["permissionDecisionReason"].as_str()
                .is_some_and(|reason| reason.contains("an unresolved shell payload")
                    && !reason.contains("--body-file"))
        {
            mismatches.push(format!("unresolved gh body needs --body-file guidance: {value}"));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// cas-cf4f: `rm` is deletion, not creation. A worker may delete inside
/// its sanctioned roots and stale Cassy runtime files (sockets, locks,
/// pid and session files) under ~/.cas; the supervisor may also clear
/// caches under /tmp. `$HOME`, `/`, `/tmp`, the repository and the
/// worktree root are never deletable, and every other delete is refused
/// as a deletion with its reason, never as "file creation".
#[test]
fn rm_is_classified_as_deletion_decision_table_cas_cf4f() {
    let root = tempfile::tempdir().expect("fixture root");
    let root_path = root.path().canonicalize().expect("canonical fixture root");
    let home = root_path.join("home");
    let main = root_path.join("main");
    let worktree = main.join(".cas/worktrees/solid-condor-23");
    let artifacts = root_path.join("artifacts");
    for dir in [home.join(".cas/sessions"), worktree.join("src"), artifacts.join("cas-cf4f/old"), main.join("node_modules")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::os::unix::fs::symlink(main.join("node_modules"), worktree.join("node_modules")).unwrap();
    for file in [
        home.join(".cas/factory-qa4cd6.gui.sock"),
        home.join(".cas/sessions/qa4cd6.json.lock"),
        home.join(".cas/sessions/qa4cd6.json"),
        home.join(".cas/daemon.pid"),
        home.join(".zshrc"),
        worktree.join("src/stale.rs"),
    ] {
        std::fs::write(file, b"").unwrap();
    }
    let tmp_cache = tempfile::Builder::new()
        .prefix("cas-cf4f-cache")
        .tempdir_in("/tmp")
        .expect("/tmp cache dir");
    let tmp_cache_path = tmp_cache.path().display().to_string();

    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let artifacts_root = Some(artifacts.display().to_string());
    let decide = |command: &str, supervisor: bool| {
        factory_write_violation(
            &bash_input(command, &worktree),
            &artifacts_root,
            None,
            supervisor,
            Some(worktree.as_path()),
        )
    };

    let allowed: Vec<(&str, String, bool)> = vec![
        ("stale socket and lock under ~/.cas", "rm -f ~/.cas/factory-qa4cd6.gui.sock ~/.cas/sessions/qa4cd6.json.lock".into(), false),
        ("stale session file", "rm ~/.cas/sessions/qa4cd6.json".into(), false),
        ("stale pid file via $HOME", "rm -f $HOME/.cas/daemon.pid".into(), false),
        ("a file in the worktree", "rm -f src/stale.rs".into(), false),
        // GH #2528: rm unlinks the worktree's symlink, not its target.
        ("a worktree symlink to a main-checkout directory", "rm -r node_modules".into(), false),
        ("task-scoped artifacts", format!("rm -rf {}", artifacts.join("cas-cf4f/old").display()), false),
        ("supervisor clears a /tmp cache", format!("rm -rf {tmp_cache_path}"), true),
    ];
    for (case, command, supervisor) in &allowed {
        assert_eq!(decide(command, *supervisor), None, "{case}: {command}");
    }

    let refused: Vec<(&str, String, bool, &str)> = vec![
        ("all of $HOME", "rm -rf ~".into(), false, "protected"),
        ("all of $HOME via the variable", "rm -rf $HOME".into(), true, "protected"),
        ("the main checkout", format!("rm -rf {}", main.display()), true, "protected"),
        ("the worktree root", "rm -rf .".into(), false, "protected"),
        ("/tmp itself", "rm -rf /tmp".into(), true, "protected"),
        ("the whole ~/.cas directory", "rm -rf ~/.cas".into(), false, "outside"),
        ("an unrelated home file", "rm ~/.zshrc".into(), false, "outside"),
        ("a symlink's target through a trailing slash", "rm -rf node_modules/".into(), false, "outside"),
        ("a worker clearing /tmp", format!("rm -rf {tmp_cache_path}"), false, "outside"),
    ];
    for (case, command, supervisor, rule) in &refused {
        let violation = decide(command, *supervisor).unwrap_or_else(|| panic!("{case} must be refused: {command}"));
        assert!(violation.matched_rule.starts_with("deletion"), "{case}: {violation:?}");
        assert!(violation.matched_rule.contains(rule), "{case}: {violation:?}");
        let denial = factory_workspace_contract_denial(
            &bash_input(command, &worktree),
            &violation,
            artifacts_root.as_deref(),
            None,
            Some(worktree.as_path()),
        );
        assert!(
            denial.contains("deletion") && !denial.contains("file creation"),
            "{case}: a delete is refused as a deletion, with its reason: {denial}"
        );
    }

    // Creation keeps its own rule: `touch` of the same socket path is
    // still refused as file creation outside the sanctioned roots.
    let created = decide("touch ~/.cas/factory-qa4cd6.gui.sock", false).expect("creation is still guarded");
    assert_eq!(created.matched_rule, "none");
}

/// cas-aa4e: a ~/.cas runtime leftover may be deleted only when it is
/// stale. A socket someone still listens on, a lock someone holds or
/// whose recorded pid is alive, a pid file or session record whose pid is
/// alive: all refused with the reason. Stale ones are allowed.
#[cfg(unix)]
#[test]
fn runtime_leftover_delete_requires_staleness_decision_table_cas_aa4e() {
    use fs2::FileExt;
    // Unix socket paths are short-limited (about 104 bytes on macOS).
    let root = tempfile::Builder::new().prefix("aa4e").tempdir_in("/tmp").expect("short root");
    let home = root.path().canonicalize().unwrap().join("h");
    let cas = home.join(".cas");
    let worktree = root.path().canonicalize().unwrap().join("wt");
    std::fs::create_dir_all(cas.join("sessions")).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();

    // A pid that has exited.
    let mut child = crate::bounded_process::Command::new("true").spawn().unwrap();
    let dead_pid = child.id();
    child.wait().unwrap();
    let live_pid = std::process::id();

    let stale_sock = cas.join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&stale_sock).unwrap());
    let live_sock = cas.join("live.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&live_sock).unwrap();
    let free_lock = cas.join("free.lock");
    std::fs::write(&free_lock, b"").unwrap();
    let held_lock = cas.join("held.lock");
    std::fs::write(&held_lock, b"").unwrap();
    let holder = std::fs::File::open(&held_lock).unwrap();
    holder.lock_exclusive().unwrap();
    let pid_lock_live = cas.join("runner.lock");
    std::fs::write(&pid_lock_live, format!("{live_pid}\n")).unwrap();
    let pid_lock_dead = cas.join("old-runner.lock");
    std::fs::write(&pid_lock_dead, format!("{dead_pid}\n")).unwrap();
    let live_pidfile = cas.join("daemon.pid");
    std::fs::write(&live_pidfile, format!("{live_pid}\n")).unwrap();
    let dead_pidfile = cas.join("old-daemon.pid");
    std::fs::write(&dead_pidfile, format!("{dead_pid}\n")).unwrap();
    let live_session = cas.join("sessions/live.json");
    std::fs::write(&live_session, format!("{{\"daemon_pid\": {live_pid}}}")).unwrap();
    let dead_session = cas.join("sessions/dead.json");
    std::fs::write(&dead_session, format!("{{\"daemon_pid\": {dead_pid}}}")).unwrap();

    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let artifacts_root = Some(root.path().join("artifacts").display().to_string());
    let decide = |path: &std::path::Path| {
        factory_write_violation(
            &bash_input(&format!("rm -f {}", path.display()), &worktree),
            &artifacts_root,
            None,
            false,
            Some(worktree.as_path()),
        )
    };

    for (case, path) in [
        ("socket with connect() refused", &stale_sock),
        ("lock nobody holds", &free_lock),
        ("lock recording a dead pid", &pid_lock_dead),
        ("pid file of a dead pid", &dead_pidfile),
        ("session record of a dead daemon", &dead_session),
    ] {
        assert_eq!(decide(path), None, "{case}: a stale leftover is deletable");
    }
    for (case, path, reason) in [
        ("socket with a live listener", &live_sock, "the socket has a listener"),
        ("lock held by another handle", &held_lock, "the lock is held"),
        ("lock recording a live pid", &pid_lock_live, "the lock's recorded pid is alive"),
        ("pid file of a live pid", &live_pidfile, "its recorded pid is alive"),
        ("session record of a live daemon", &live_session, "its recorded pid is alive"),
    ] {
        let violation = decide(path).unwrap_or_else(|| panic!("{case} must be refused"));
        assert_eq!(violation.matched_rule, live_runtime_rule(reason), "{case}: {violation:?}");
    }
    drop(holder);
}

#[test]
fn home_paths_in_read_only_commands_are_not_write_targets() {
    for command in [
        r#"printenv CLAUDE_CONFIG_DIR || echo "unset - using default ~/.claude""#,
        "grep -n claude ~/.zshrc | head",
        "file ~/.local/bin/claude; head -c 400 ~/.local/bin/claude | strings | head",
        "echo cp ~/.zshrc",
    ] {
        assert!(
            bash_write_targets(command).is_empty(),
            "read-only command must not identify a write target: {command}"
        );
    }
}

#[test]
fn quoted_redirect_character_is_not_a_redirect() {
    assert!(bash_write_targets(r#"echo "a > ~/.claude""#).is_empty());
}

#[test]
fn merged_parser_keeps_both_sides_fail_closed_write_forms() {
    let targets = bash_write_targets(
        "env MODE=test touch /tmp/from-env && printf proof >> /tmp/append-log; (/usr/bin/mkdir /tmp/from-path)",
    );
    for target in ["/tmp/from-env", "/tmp/append-log", "/tmp/from-path"] {
        assert!(
            targets.iter().any(|actual| actual == target),
            "merged parser must retain guarded target {target:?}: {targets:?}"
        );
    }
}

#[test]
#[cfg(unix)]
fn gh_2478_glob_lookup_has_a_literal_artifact_retry() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().canonicalize().unwrap();
    let worktree = home.join("project");
    let cas_root = crate::store::init_cas_dir(&worktree).unwrap();
    let artifacts = home.join("artifact space");
    let task_id = "cas-a1fd";
    let task_dir = crate::config::project_factory_artifacts_root(&cas_root, &artifacts).join(task_id);
    std::fs::create_dir_all(&task_dir).unwrap();
    std::fs::write(cas_root.join("config.toml"), format!(
        "[factory]\nartifacts_root = {:?}\n", artifacts.to_str().unwrap(),
    )).unwrap();
    let mut worker = cas_types::Agent::new("gh-2478-session".into(), "gh-2478-worker".into());
    worker.role = cas_types::AgentRole::Worker;
    worker.factory_session = Some("gh-2478-factory".into());
    let agents = crate::store::open_agent_store(&cas_root).unwrap();
    agents.register(&worker).unwrap();
    let mut task = cas_types::Task::new(task_id.into(), "Artifact proof".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some(worker.id.clone());
    crate::store::open_task_store(&cas_root).unwrap().add(&task).unwrap();
    agents.try_claim(task_id, &worker.id, 600, None).unwrap();
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_AGENT_NAME", &worker.name);
    env.set("CAS_FACTORY_SESSION", worker.factory_session.as_deref().unwrap());
    env.set("CAS_SESSION_ID", &worker.id);
    env.set("CAS_CLONE_PATH", &worktree);
    env.set("CAS_ROOT", &cas_root);

    let decide = |command: &str| {
        let input = bash_input(command, &worktree);
        serde_json::to_value(handle_pre_tool_use(&input, Some(&cas_root)).unwrap()).unwrap()
            ["hookSpecificOutput"].clone()
    };
    let glob = shell_quote_path(&artifacts.join("*").join(task_id));
    let unresolved = decide(&format!("A=$(compgen -G {glob} | head -1); mkdir -p \"$A/regional\""));
    assert_eq!(unresolved["permissionDecision"], "deny");
    let reason = unresolved["permissionDecisionReason"].as_str().unwrap();
    assert_eq!(crate::gates::codes_in(reason), ["H-29"]);
    // cas-6eef: the code, the allowed roots and a two-line body.
    assert!(
        reason.contains(worktree.to_str().unwrap()) && reason.contains(artifacts.to_str().unwrap())
            && reason.lines().count() <= 2 && reason.len() <= 1000,
        "{reason}"
    );
    let assignment = reason.split('`').find(|part| part.starts_with("ARTIFACT_DIR=")).unwrap();
    let retry = format!("{assignment}; mkdir -p \"$ARTIFACT_DIR/regional\"");
    assert_eq!(decide(&retry)["permissionDecision"], "allow");
    let status = crate::bounded_process::Command::new("bash").args(["-c", &retry])
        .current_dir(&worktree).status().unwrap();
    assert!(status.success());
    assert!(task_dir.join("regional").is_dir());

    let outside = home.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, task_dir.join("outside")).unwrap();
    let refused = decide(&format!("{assignment}; mkdir -p \"$ARTIFACT_DIR/outside/regional\""));
    assert_eq!(refused["permissionDecision"], "deny");
    assert_eq!(crate::gates::codes_in(refused["permissionDecisionReason"].as_str().unwrap()), ["H-29"]);
}

#[test]
fn cas_2366_chained_assignments_resolve_before_workspace_checks() {
    let root = tempfile::tempdir().expect("fixture root");
    let root_path = root.path().canonicalize().unwrap();
    let worktree = root_path.join("worktree");
    let artifacts = root_path.join("artifacts");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&artifacts).unwrap();
    let artifacts_root = Some(artifacts.display().to_string());

    for (suffix, command) in [
        ("cas-2366/post", format!("R={}; P=$R/cas-2366/post; mkdir -p $P", artifacts.display())),
        ("cas-2366/post/more", format!("R={}; P=$R/cas-2366/post; Q=${{P}}/more; mkdir -p \"$Q\"", artifacts.display())),
    ] {
        assert_eq!(bash_write_targets(&command), vec![artifacts.join(suffix).display().to_string()]);
        assert_eq!(factory_write_violation(
            &bash_input(&command, &worktree), &artifacts_root, None, true, Some(&worktree)
        ), None, "known assignment chain must resolve inside artifacts: {command}");
    }

    let command = "R=..; mkdir -p $R/x";
    assert_eq!(bash_write_targets(command), vec!["../x"]);
    let violation = factory_write_violation(
        &bash_input(command, &worktree), &artifacts_root, None, true, Some(&worktree)
    ).expect("resolved path outside the worktree remains guarded");
    assert_eq!(violation.resolved_path, root_path.join("x"));
    assert_eq!(violation.matched_rule, "none");

    let command = "P=$UNKNOWN/x; mkdir -p $P";
    let violation = factory_write_violation(
        &bash_input(command, &worktree), &artifacts_root, None, true, Some(&worktree)
    ).expect("unknown values remain guarded");
    assert_eq!(violation.matched_rule, "unresolved shell variable");
}

#[test]
fn bash_rm_targets_expand_loop_variables() {
    // cas-cf4f: rm operands are deletion targets, still expanded and guarded.
    let targets: Vec<String> = bash_delete_targets(
        "B=cas-cli/src/builtins; for h in codex grok; do for sk in cas-html-reports cas-dataviz; do rm -rf $B/$h/skills/$sk; done; done",
    )
    .into_iter()
    .map(|(target, recursive)| {
        assert!(recursive, "-rf is recursive");
        target
    })
    .collect();
    for target in [
        "cas-cli/src/builtins/codex/skills/cas-html-reports",
        "cas-cli/src/builtins/codex/skills/cas-dataviz",
        "cas-cli/src/builtins/grok/skills/cas-html-reports",
        "cas-cli/src/builtins/grok/skills/cas-dataviz",
    ] {
        assert!(
            targets.iter().any(|actual| actual == target),
            "rm target should be expanded and guarded: {target:?}; got {targets:?}"
        );
    }
}

#[test]
fn bash_python_heredoc_extracts_open_rewrite_target() {
    let targets = bash_write_targets(
        "python3 - <<'PY'\np='cas-cli/src/builtins/skills/example.html'; s=open(p).read(); open(p,'w').write(s)\nPY",
    );
    assert!(
        targets
            .iter()
            .any(|target| target == "cas-cli/src/builtins/skills/example.html"),
        "Python heredoc open() target must be guarded: {targets:?}"
    );
}

#[test]
fn bash_heredoc_js_regex_literal_is_not_a_write_target() {
    let targets =
        bash_write_targets("cat > scripts/x.mjs <<'EOF'\nconst ok = /s/.test(\"s\");\nEOF");

    assert_eq!(targets, vec!["scripts/x.mjs"]);
}

#[test]
fn bash_heredoc_body_paths_are_opaque_but_redirect_target_is_guarded() {
    let cwd = tempfile::tempdir().expect("worktree");
    std::fs::create_dir(cwd.path().join("scripts")).expect("scripts directory");
    let body_only = bash_input(
        "cat > scripts/x.mjs <<'EOF'\nconst output = \"/etc/x\";\ntouch /etc/cas-heredoc-body\nEOF",
        cwd.path(),
    );
    assert_eq!(
        factory_write_violation(&body_only, &None, None, false, Some(cwd.path())),
        None,
        "an absolute path in heredoc content is not a write target"
    );

    let outside_redirect =
        bash_input("cat > /etc/x <<'EOF'\nconst ok = true;\nEOF", cwd.path());
    assert_eq!(
        factory_write_violation(&outside_redirect, &None, None, false, Some(cwd.path()))
            .map(|violation| violation.resolved_path),
        canonicalize_for_containment(std::path::Path::new("/etc/x")),
        "an absolute redirect target must remain guarded"
    );
}

#[test]
fn issue_payload_script_text_is_not_a_workspace_target() {
    let cwd = tempfile::tempdir().expect("worktree");
    let target = cwd.path().join("tests/generated.ts");
    std::fs::create_dir_all(target.parent().expect("target parent")).expect("target dir");
    let target = target.to_string_lossy();
    let commands = [
        format!("cat > '{target}' <<'EOF'\nconst closing = '</script>';\nEOF"),
        format!(
            "python3 - <<'PY'\nfrom pathlib import Path\npath = '{target}'\nsource = source.replace(\"${{canonicalEmail}}\", canonical_email)\nPath(path).write_text(source)\nPY"
        ),
        format!(
            "python3 - <<'PY'\nfrom pathlib import Path\npath = '{target}'\nsource = \"target.$transaction(async () => true)\"\nPath(path).write_text(source)\nPY"
        ),
        format!(
            "python3 - <<'PY'\nfrom pathlib import Path\npath = '{target}'\nreplacement = \"{{{{ a }}}} / {{{{ b }}}}\"\nPath(path).write_text(replacement)\nPY"
        ),
        format!(
            "python3 - <<'PY'\nfrom pathlib import Path\npath = '{target}'\nreplacement = \"/{{{{ learnerCards.length }}}}\"\nPath(path).write_text(replacement)\nPY"
        ),
        format!(
            "python3 - <<'PY'\nfrom pathlib import Path\npath = '{target}'\nsource = \"learner:${{s.workspaceId}}:${{s.projectSlug}}:${{s.itemId}}\"\nPath(path).write_text(source)\nPY"
        ),
    ];

    for command in commands {
        let input = bash_input(&command, cwd.path());
        assert_eq!(
            bash_write_targets(&command),
            vec![target.to_string()],
            "only the actual output file is a target: {command}"
        );
        assert_eq!(
            factory_write_violation(&input, &None, None, false, Some(cwd.path())),
            None,
            "in-worktree issue payload must be allowed: {command}"
        );
    }
}

#[test]
fn script_write_targets_are_structural_and_outside_paths_remain_denied() {
    let cwd = tempfile::tempdir().expect("worktree");
    let inside = cwd.path().join("generated.ts");
    for command in [
        format!(
            "python3 -c 'from pathlib import Path; Path(\"{}\").write_text(\"/{{{{ not a path }}}}\")'",
            inside.display()
        ),
        format!(
            "node -e 'require(\"fs\").writeFileSync(\"{}\", \"target.$transaction\")'",
            inside.display()
        ),
    ] {
        let input = bash_input(&command, cwd.path());
        assert_eq!(
            factory_write_violation(&input, &None, None, false, Some(cwd.path())),
            None,
            "embedded script strings must not become targets: {command}"
        );
    }

    for (command, expected) in [
        (
            "python3 -c 'from pathlib import Path; Path(\"/tmp/cas-script-escape\").write_text(\"ok\")'",
            "/tmp/cas-script-escape",
        ),
        (
            "node -e 'require(\"fs\").writeFileSync(\"/tmp/cas-script-escape\", \"ok\")'",
            "/tmp/cas-script-escape",
        ),
        (
            "install -D source /tmp/cas-install-escape",
            "/tmp/cas-install-escape",
        ),
    ] {
        let input = bash_input(command, cwd.path());
        assert_eq!(
            factory_write_violation(&input, &None, None, false, Some(cwd.path()))
                .map(|violation| violation.resolved_path),
            canonicalize_for_containment(std::path::Path::new(expected)),
            "outside script/install targets must remain denied: {command}"
        );
    }
}

/// cas-becd (GH #922): the factory hook refused a heredoc'd Node script
/// that wrote a temp file named `${file}.${process.pid}.tmp`: the JS
/// template literal reached the shell expander and read as an unresolved
/// shell variable outside the worktree. Replays that shape (heredoc and
/// `-e`) and keeps literal-prefix escapes denied.
#[test]
fn template_literal_script_targets_resolve_as_javascript_cas_becd() {
    let cwd = tempfile::tempdir().expect("worktree");
    for command in [
        "node - <<'EOF'\nconst fs = require('fs');\nfor (const file of process.argv.slice(2)) {\n  const tmp = `${file}.${process.pid}.tmp`;\n  fs.writeFileSync(`${file}.${process.pid}.tmp`, fs.readFileSync(file));\n  fs.renameSync(tmp, file);\n}\nEOF",
        "node -e 'require(\"fs\").writeFileSync(`${file}.tmp`, \"x\")'",
        "node - <<'EOF'\nconst fs = require('fs');\nfs.writeFileSync(`out/${name}.json`, '{}');\nEOF",
        "node - <<'EOF'\nconst dir = \"generated\";\nrequire('fs').writeFileSync(`${dir}/${name}.ts`, '');\nEOF",
    ] {
        let input = bash_input(command, cwd.path());
        assert_eq!(
            factory_write_violation(&input, &None, None, false, Some(cwd.path())),
            None,
            "an in-worktree template-literal write must be allowed: {command}"
        );
    }

    for (command, expected) in [
        (
            "node - <<'EOF'\nrequire('fs').writeFileSync(`/tmp/cas-template-escape-${name}`, 'x');\nEOF",
            "/tmp/cas-template-escape-_",
        ),
        (
            "node - <<'EOF'\nconst dir = \"/tmp\";\nrequire('fs').writeFileSync(`${dir}/cas-template-escape`, 'x');\nEOF",
            "/tmp/cas-template-escape",
        ),
    ] {
        let input = bash_input(command, cwd.path());
        let violation = factory_write_violation(&input, &None, None, false, Some(cwd.path()))
            .unwrap_or_else(|| panic!("an outside template-literal write must stay denied: {command}"));
        assert_eq!(violation.evaluated_path, expected, "{command}");
        assert_eq!(violation.matched_rule, "none", "resolved as a path, not a shell variable");
    }

    let no_assignments = std::collections::HashMap::new();
    assert_eq!(script_template_target("${file}.${process.pid}.tmp", &no_assignments), None);
    assert_eq!(
        script_template_target("out/${a}-${b}.json", &no_assignments).as_deref(),
        Some("out/_-_.json")
    );
    assert_eq!(script_template_target("out/${unterminated", &no_assignments), None);
}

#[test]
fn sed_substitution_expression_is_not_a_write_target() {
    assert!(bash_write_targets("sed 's/a/b/' input.txt").is_empty());
}

#[test]
fn factory_guard_allows_variable_rm_and_heredoc_inside_registered_worktree() {
    let cwd = tempfile::tempdir().expect("worktree");
    let mut env = TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", None)]);
    env.set("CAS_CLONE_PATH", cwd.path());
    for command in [
        "B=cas-cli/src/builtins; for h in codex grok; do rm -rf $B/$h/skills/cas-dataviz; done",
        "python3 - <<'PY'\np='cas-cli/src/builtins/skills/example.html'; open(p,'w').write('ok')\nPY",
    ] {
        let input = bash_input(command, cwd.path());
        assert_eq!(
            factory_unsanctioned_write_path(&input, &None, None, false),
            None,
            "registered worktree write should be sanctioned: {command}"
        );
    }
}

#[test]
fn actual_write_destinations_still_resolve_to_unsanctioned_paths() {
    let home = tempfile::tempdir().expect("home");
    let cwd = tempfile::tempdir().expect("worktree");
    let mut env = TestEnvGuard::with_optional_vars(&[("HOME", None)]);
    env.set("HOME", home.path());

    for (command, expected) in [
        ("echo hi > ~/stray", "stray"),
        ("cp source ~/copy", "copy"),
        ("mv source ~/moved", "moved"),
        ("tee ~/captured", "captured"),
        ("touch ~/touched", "touched"),
        ("mkdir ~/created", "created"),
    ] {
        let input = bash_input(command, cwd.path());
        assert_eq!(
            factory_unsanctioned_write_path(&input, &None, None, false),
            canonicalize_for_containment(&home.path().join(expected)),
            "write must remain guarded: {command}"
        );
    }
}

#[test]
fn configured_scratch_root_allows_its_children_and_denies_escape() {
    let cwd = tempfile::tempdir().expect("worktree");
    let input = bash_input("true", cwd.path());
    let scratch = std::path::PathBuf::from("/var/lib/cas-3bd6-scratch");
    let scratch_root = scratch.to_string_lossy().to_string();
    let outside = std::path::PathBuf::from("/var/lib/cas-3bd6-outside/stray.log");

    assert_eq!(
        unsanctioned_factory_path(
            &input,
            &None,
            Some(&scratch_root),
            false,
            &scratch.join("logs/build.log").to_string_lossy(),
        ),
        None,
        "configured scratch root must permit nested output"
    );
    assert_eq!(
        unsanctioned_factory_path(
            &input,
            &None,
            Some(&scratch_root),
            false,
            &scratch.join("../escape.log").to_string_lossy(),
        ),
        canonicalize_for_containment(&scratch.parent().unwrap().join("escape.log")),
        "a lexical parent traversal must not escape the configured root"
    );
    assert_eq!(
        unsanctioned_factory_path(
            &input,
            &None,
            Some(&scratch_root),
            false,
            &outside.to_string_lossy(),
        ),
        canonicalize_for_containment(&outside),
        "configured scratch enforcement must deny unrelated host paths"
    );
}

#[test]
fn sanctioned_static_prefix_allows_dynamic_creation_suffixes_cas_6ada() {
    let _env = TestEnvGuard::temp_home();
    let root = tempfile::tempdir().unwrap();
    let worktree = root.path().join("worktree");
    let artifacts = root.path().join("artifacts");
    let scratch = root.path().join("scratch");
    for path in [&worktree, &artifacts, &scratch] { std::fs::create_dir_all(path).unwrap(); }
    let artifacts_root = Some(artifacts.display().to_string());
    let scratch_root = scratch.display().to_string();
    for base in [&worktree, &artifacts, &scratch] {
        for command in [
            format!("mkdir -p {}/run-$$; printf proof > {}/run-$$/all.jsonl", base.display(), base.display()),
            format!("printf proof > {}/run-${{RUN_ID}}/all.jsonl", base.display()),
            format!("S={}/violet-logs-$$; mkdir -p \"$S\"; printf proof > \"$S/all.jsonl\"", base.display()),
            format!("R={}; S=$R/violet-logs-$RUN_ID; mkdir -p $S; printf proof > $S/all.jsonl", base.display()),
        ] {
            assert_eq!(factory_write_violation(&bash_input(&command, &worktree), &artifacts_root,
                Some(&scratch_root), true, Some(&worktree)), None, "sanctioned static prefix: {command}");
        }
    }
}

#[test]
fn variable_root_denial_names_the_unexpanded_variable_cas_6ada() {
    let _env = TestEnvGuard::temp_home();
    let worktree = tempfile::tempdir().unwrap();
    let input = bash_input("printf proof > $UNKNOWN_ROOT/all.jsonl", worktree.path());
    let violation = factory_write_violation(&input, &None, None, false, Some(worktree.path())).unwrap();
    let reason = factory_workspace_contract_denial(&input, &violation, None, None, Some(worktree.path()));
    assert!(reason.contains("$UNKNOWN_ROOT"));
}

#[test]
fn dynamic_creation_prefix_keeps_boundary_traversal_and_delete_guards_cas_6ada() {
    use std::os::unix::fs::symlink;
    let _env = TestEnvGuard::temp_home();
    let root = tempfile::tempdir().unwrap();
    let worktree = root.path().join("worktree");
    let scratch = root.path().join("scratch");
    let outside = root.path().join("outside");
    for path in [&worktree, &scratch, &outside] { std::fs::create_dir_all(path).unwrap(); }
    symlink(&outside, scratch.join("escape")).unwrap();
    let scratch_root = scratch.display().to_string();
    for command in [
        format!("printf proof > {}$ROOT_SUFFIX/file", scratch.display()),
        format!("printf proof > {}-lookalike/$RUN/file", scratch.display()),
        format!("printf proof > {}/run-$RUN/../../outside/file", scratch.display()),
        format!("printf proof > {}/escape/run-$RUN/file", scratch.display()),
        format!("rm -rf {}/run-$$", scratch.display()),
        "printf proof > ${UNKNOWN_ROOT}/file".to_string(),
    ] {
        assert!(factory_write_violation(&bash_input(&command, &worktree), &None,
            Some(&scratch_root), false, Some(&worktree)).is_some(), "must retain guard: {command}");
    }
}

#[test]
fn relative_worktree_writes_remain_sanctioned_and_bare_tmp_is_denied() {
    let cwd = tempfile::tempdir().expect("worktree");
    let _env = TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", None)]);
    let input = bash_input("true", cwd.path());

    assert_eq!(
        unsanctioned_factory_path(&input, &None, None, false, "relative-output.log"),
        None,
        "relative outputs resolve inside the current worktree"
    );
    assert_eq!(
        unsanctioned_factory_path(
            &input,
            &None,
            None,
            false,
            &std::env::temp_dir()
                .join("cas-3bd6-tool-temp.log")
                .to_string_lossy(),
        ),
        canonicalize_for_containment(&std::env::temp_dir().join("cas-3bd6-tool-temp.log")),
        "bare system temp must remain outside the workspace contract"
    );
}

#[test]
fn registered_worktree_allows_sibling_subtrees_when_cwd_is_nested() {
    let cwd = tempfile::tempdir().expect("worktree");
    let frontend = cwd.path().join("apps/frontend");
    let backend = cwd.path().join("apps/backend");
    std::fs::create_dir_all(&frontend).expect("frontend");
    std::fs::create_dir_all(&backend).expect("backend");
    let clone_path = cwd.path().to_string_lossy().to_string();
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(clone_path.as_str()))]);
    let input = bash_input("true", &backend);

    assert_eq!(
        unsanctioned_factory_path(
            &input,
            &None,
            None,
            false,
            &frontend.join("new-component.ts").to_string_lossy(),
        ),
        None,
        "the registered worktree root must permit every nested subtree"
    );
}

#[cfg(unix)]
#[test]
fn symlinked_registered_worktree_root_is_canonicalized() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().expect("parent");
    let real_root = parent.path().join("real-worktree");
    let linked_root = parent.path().join("linked-worktree");
    std::fs::create_dir_all(real_root.join("apps/frontend")).expect("real root");
    std::fs::create_dir_all(real_root.join("apps/backend")).expect("real subtrees");
    symlink(&real_root, &linked_root).expect("worktree symlink");
    let clone_path = linked_root.to_string_lossy().to_string();
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(clone_path.as_str()))]);
    let input = bash_input("true", &linked_root.join("apps/backend"));

    assert_eq!(
        unsanctioned_factory_path(
            &input,
            &None,
            None,
            false,
            &linked_root
                .join("apps/frontend/new-component.ts")
                .to_string_lossy(),
        ),
        None,
        "symlinked registered roots must compare by their canonical target"
    );
}

/// GH #1603: an inline relative Python write from the real artifact cwd
/// must receive the same decision as its configured symlink spelling.
#[cfg(unix)]
#[test]
fn configured_artifact_symlink_and_realpath_writes_agree_cas_a767() {
    use std::os::unix::fs::symlink;
    let mut env = TestEnvGuard::temp_home();
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let cas_root = crate::store::init_cas_dir(&root.join("project")).unwrap();
    let worktree = root.join("worktree");
    let real_base = root.join("real-artifacts");
    let logical_base = root.join("configured-artifacts");
    let outside = root.join("outside");
    for dir in [&worktree, &real_base, &outside] { std::fs::create_dir_all(dir).unwrap(); }
    symlink(&real_base, &logical_base).unwrap();
    std::fs::write(cas_root.join("config.toml"), format!("[factory]\nartifacts_root = {:?}\n", logical_base.display().to_string())).unwrap();
    let logical_root = crate::config::resolved_factory_artifact_paths(&cas_root,
        Some(logical_base.to_str().unwrap())).project_root;
    let real_root = real_base.join(logical_root.strip_prefix(&logical_base).unwrap());
    std::fs::create_dir_all(real_root.join("cas-a767")).unwrap();
    symlink(&outside, real_root.join("cas-a767/escape")).unwrap();
    std::fs::write(real_root.join("cas-a767/existing.json"), "{}").unwrap();
    for (key, value) in [("CAS_AGENT_ROLE", "worker"), ("CAS_FACTORY_MODE", "1"),
        ("CAS_HOOK_HARNESS", "codex"), ("CAS_AGENT_NAME", "worker-a767"),
        ("CAS_FACTORY_SESSION", "artifact-root-a767")] { env.set(key, value); }
    env.set("CAS_CLONE_PATH", &worktree);
    env.set("CAS_ROOT", &cas_root);
    let run = |cwd: &Path, path: &str| {
        // Codex projects exec_command as Bash/command plus workdir, while
        // the hook's turn cwd remains the worker's assigned checkout.
        let input = tool_input("Bash", serde_json::json!({
            "command": format!("python3 -c \"from pathlib import Path; Path('{path}').write_text('{{}}')\""),
            "workdir": cwd,
        }), &worktree);
        serde_json::to_value(handle_pre_tool_use(&input, Some(&cas_root)).unwrap()).unwrap()
    };
    let mut denials = Vec::new();
    for cwd in [logical_root.join("cas-a767"), real_root.join("cas-a767")] {
        for path in ["helper-audit.json", "new/nested.json", "existing.json"] {
            let output = run(&cwd, path);
            assert_ne!(output["hookSpecificOutput"]["permissionDecision"], "deny", "cwd={} target={path}: {output}", cwd.display());
        }
        let output = run(&cwd, "escape/helper-audit.json");
        assert_eq!(output["hookSpecificOutput"]["permissionDecision"], "deny", "{output}");
        let denial = output["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap().to_string();
        assert!(denial.contains(&outside.join("helper-audit.json").display().to_string()), "{denial}");
        denials.push(denial);
    }
    // Both spellings and their escape controls have run; every refusal
    // carries the gate code.
    for denial in denials {
        assert_eq!(crate::gates::codes_in(&denial), ["H-29"], "{denial}");
    }
}

#[cfg(unix)]
#[test]
fn symlinked_worktree_subtree_that_escapes_is_denied() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().expect("parent");
    let worktree = parent.path().join("worktree");
    let outside = parent.path().join("outside");
    std::fs::create_dir_all(&worktree).expect("worktree");
    std::fs::create_dir_all(&outside).expect("outside");
    symlink(&outside, worktree.join("link-out")).expect("escape symlink");
    let clone_path = worktree.to_string_lossy().to_string();
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(clone_path.as_str()))]);
    let input = bash_input("true", worktree.as_path());
    let target = worktree.join("link-out/escape.txt");

    assert_eq!(
        unsanctioned_factory_path(&input, &None, None, false, &target.to_string_lossy(),),
        canonicalize_for_containment(&outside.join("escape.txt")),
        "canonical containment must reject a symlinked subtree outside the worktree"
    );
}

#[cfg(unix)]
#[test]
fn dangling_symlink_write_is_denied() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().expect("parent");
    let worktree = parent.path().join("worktree");
    std::fs::create_dir_all(&worktree).expect("worktree");
    symlink(worktree.join("missing-target"), worktree.join("dangling"))
        .expect("dangling symlink");
    let clone_path = worktree.to_string_lossy().to_string();
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(clone_path.as_str()))]);
    let input = bash_input("true", worktree.as_path());
    let target = worktree.join("dangling/escape.txt");

    assert_eq!(
        unsanctioned_factory_path(&input, &None, None, false, &target.to_string_lossy()),
        Some(target),
        "unresolvable symlink targets must fail closed"
    );
}

#[test]
fn refreshed_registered_worktree_is_used_mid_session() {
    let cas_root = tempfile::tempdir().expect("cas root");
    let first_root = tempfile::tempdir().expect("first worktree");
    let second_root = tempfile::tempdir().expect("refreshed worktree");
    let first_path = first_root.path().to_string_lossy().to_string();
    let second_path = second_root.path().to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_SESSION_ID", Some("refresh-session")),
        ("CAS_CLONE_PATH", Some(first_path.as_str())),
    ]);

    let agent_store = open_agent_store(cas_root.path()).expect("agent store");
    let mut agent = Agent::new("refresh-session".to_string(), "refresh-worker".to_string());
    agent.role = AgentRole::Worker;
    agent
        .metadata
        .insert("clone_path".to_string(), first_path.clone());
    agent_store.register(&agent).expect("register worker");

    let input = bash_input("true", &second_root.path().join("apps/backend"));
    assert_eq!(
        registered_factory_worktree_root(&mut ToolHookStores::new(cas_root.path()), &input,)
            .as_deref(),
        Some(first_root.path()),
        "the initial durable registration should be authoritative"
    );

    agent
        .metadata
        .insert("clone_path".to_string(), second_path.clone());
    agent_store.update(&agent).expect("refresh worker");
    let mut stores = ToolHookStores::new(cas_root.path());
    let refreshed = registered_factory_worktree_root(&mut stores, &input)
        .expect("refreshed registered root");
    assert_eq!(refreshed, second_root.path());
    assert_eq!(
        unsanctioned_factory_path_with_worktree(
            &input,
            &None,
            None,
            false,
            &second_root
                .path()
                .join("apps/frontend/new-component.ts")
                .to_string_lossy(),
            Some(&refreshed),
        ),
        None,
        "PreToolUse must see a refreshed worktree binding without a new process"
    );
}

#[test]
fn codex_exec_redirection_admission_uses_workdir_or_names_its_omission_cas_0224() {
    let mut env = TestEnvGuard::temp_home();
    let project = env.home().join("project");
    let cas_root = crate::store::init_cas_dir(&project).unwrap();
    let worktree = cas_root.join("worktrees/worker-0224");
    let child = worktree.join("hub-web");
    let outside = cas_root.join("worktrees/outside.log");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::create_dir_all(worktree.join("target")).unwrap();
    env.set("CAS_HOOK_HARNESS", "codex");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_CLONE_PATH", &worktree);

    let mut mismatches = Vec::new();
    for (command, workdir, expected, missing_workdir, unbound, no_root) in [
        ("printf x > ../target/check.log 2>&1".to_string(), Some(child.clone()), "allow", false, false, false),
        ("printf x > ../target/check.log 2>&1".to_string(), Some("hub-web".into()), "allow", false, false, false),
        ("printf x > target/check.log 2>&1".to_string(), None, "allow", false, false, false),
        ("printf x > ../target/check.log 2>&1".to_string(), None, "deny", true, false, false),
        ("printf x > ../../outside.log".to_string(), Some(child), "deny", false, false, false),
        (format!("printf x > '{}'", worktree.join("target/check.log").display()), None, "allow", false, false, false),
        (format!("printf x > '{}'", outside.display()), None, "deny", false, false, false),
        (format!(r#"printf x > '{}'; sh -c "cd '{}' && printf y > outside.log""#,
            outside.display(), outside.parent().unwrap().display()), None, "deny", false, false, false),
        (format!("cd '{}' && printf x > outside.log", outside.parent().unwrap().display()),
            None, "deny", false, false, false),
        ("printf x > outside.log".to_string(), Some(outside.parent().unwrap().to_path_buf()),
            "deny", false, true, false),
        ("printf x > outside.log".to_string(), Some(outside.parent().unwrap().to_path_buf()),
            "deny", false, true, true),
    ] {
        if no_root {
            env.remove("CAS_ROOT");
        }
        if unbound {
            env.remove("CAS_CLONE_PATH");
        } else {
            env.set("CAS_CLONE_PATH", &worktree);
        }
        // Codex 0.163 projects exec_command as Bash/command with turn cwd.
        // The optional workdir models the upstream projection once fixed.
        let mut input = bash_input(&command, &worktree);
        if let Some(workdir) = workdir {
            input.tool_input.as_mut().unwrap()["workdir"] = serde_json::json!(workdir);
        }
        let value = serde_json::to_value(handle_pre_tool_use(
            &input, (!no_root).then_some(cas_root.as_path()),
        ).unwrap()).unwrap();
        let specific = &value["hookSpecificOutput"];
        let reason = specific["permissionDecisionReason"].as_str().unwrap_or("");
        let decision = if value == serde_json::json!({}) {
            "allow" // Codex accepts an empty response for no-op admission.
        } else {
            specific["permissionDecision"].as_str().unwrap_or("")
        };
        if decision != expected {
            mismatches.push(format!("{command}, {:?}: expected {expected}, got {value}", input.tool_input));
        }
        if missing_workdir {
            if !["../target/check.log", "hook input omits workdir", "absolute in-worktree path"]
                .iter().all(|part| reason.contains(part))
                || reason.contains(&cas_root.join("worktrees/target/check.log").display().to_string())
                || reason.contains("outside")
            {
                mismatches.push(format!("missing-workdir refusal must explain uncertainty without a guessed escape: {value}"));
            }
        } else if expected == "deny" && (!reason.contains(&outside.display().to_string())
            || reason.contains("hook input omits workdir")) {
            mismatches.push(format!("real escape must name its destination: {value}"));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

#[test]
fn pre_tool_uses_registered_worktree_for_nested_cwd() {
    let cas_root = tempfile::tempdir().expect("cas root");
    let worktree = tempfile::tempdir().expect("worktree");
    let frontend = worktree.path().join("apps/frontend");
    let backend = worktree.path().join("apps/backend");
    std::fs::create_dir_all(&frontend).expect("frontend");
    std::fs::create_dir_all(&backend).expect("backend");
    let clone_path = worktree.path().to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_SESSION_ID", Some("registered-session")),
        ("CAS_CLONE_PATH", None),
    ]);

    let agent_store = open_agent_store(cas_root.path()).expect("agent store");
    let mut agent = Agent::new(
        "registered-session".to_string(),
        "registered-worker".to_string(),
    );
    agent.role = AgentRole::Worker;
    agent.metadata.insert("clone_path".to_string(), clone_path);
    agent_store.register(&agent).expect("register worker");
    let mut task = cas_types::Task::new("cas-nested".into(), "Nested cwd edit".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("registered-session".into());
    crate::store::open_task_store(cas_root.path()).expect("task store").add(&task).expect("task");

    let input = HookInput {
        session_id: "native-session-id".to_string(),
        cwd: backend.to_string_lossy().to_string(),
        hook_event_name: "PreToolUse".to_string(),
        tool_name: Some("Write".to_string()),
        tool_input: Some(serde_json::json!({
            "file_path": frontend.join("new-component.ts")
        })),
        agent_role: Some("worker".to_string()),
        ..HookInput::default()
    };

    let output = handle_pre_tool_use(&input, Some(cas_root.path())).expect("handler ok");
    let value = serde_json::to_value(output).expect("hook output JSON");
    assert_eq!(
        value["hookSpecificOutput"]["permissionDecision"], "allow",
        "a registered worktree sibling must not be rejected: {value}"
    );
}

#[test]
fn outside_worktree_with_similar_prefix_stays_denied() {
    let parent = tempfile::tempdir().expect("parent");
    let worktree = parent.path().join("worktree");
    let sibling = parent.path().join("worktree-sibling");
    std::fs::create_dir_all(&worktree).expect("worktree");
    std::fs::create_dir_all(&sibling).expect("sibling");
    let clone_path = worktree.to_string_lossy().to_string();
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(clone_path.as_str()))]);
    let input = bash_input("true", worktree.as_path());
    let target = sibling.join("not-allowed.txt");

    assert_eq!(
        unsanctioned_factory_path(&input, &None, None, false, &target.to_string_lossy(),),
        canonicalize_for_containment(&target),
        "a sibling path sharing the root's string prefix must remain outside"
    );
}

#[test]
fn cwd_outside_registered_worktree_stays_denied() {
    let worktree = tempfile::tempdir().expect("worktree");
    let outside = tempfile::tempdir().expect("outside");
    let clone_path = worktree.path().to_string_lossy().to_string();
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(clone_path.as_str()))]);
    let input = bash_input("true", outside.path());
    let target = outside.path().join("not-allowed.txt");

    assert_eq!(
        unsanctioned_factory_path(&input, &None, None, false, &target.to_string_lossy()),
        canonicalize_for_containment(&target),
        "an out-of-worktree cwd must not become a sanctioned write root"
    );
}

#[test]
fn workspace_rejection_log_contains_path_rule_and_payload_size() {
    let cas_root = tempfile::tempdir().expect("cas root");
    let outside = tempfile::tempdir().expect("outside");
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_FACTORY_SESSION", Some("workspace-contract-test")),
        ("CAS_AGENT_NAME", Some("test-worker")),
        ("CAS_AGENT_ROLE", Some("worker")),
    ]);
    let input = HookInput {
        session_id: "test-session".to_string(),
        cwd: outside.path().to_string_lossy().to_string(),
        tool_name: Some("Write".to_string()),
        tool_input: Some(serde_json::json!({
            "file_path": "/not-sanctioned/escape.txt",
            "content": "payload"
        })),
        ..HookInput::default()
    };
    let violation = FactoryWriteViolation {
        evaluated_path: "/not-sanctioned/escape.txt".to_string(),
        resolved_path: std::path::PathBuf::from("/not-sanctioned/escape.txt"),
        matched_rule: "none",
    };

    log_factory_workspace_rejection(cas_root.path(), &input, &violation);
    let log_path = cas_root.path().join(format!(
        "logs/factory-session-{}.log",
        chrono::Utc::now().format("%Y-%m-%d")
    ));
    let line = std::fs::read_to_string(log_path).expect("workspace rejection log");
    let record: serde_json::Value = serde_json::from_str(line.trim()).expect("JSON event");
    let expected_payload_bytes = serde_json::to_vec(input.tool_input.as_ref().unwrap())
        .unwrap()
        .len()
        .to_string();
    assert_eq!(record["event"], "workspace_contract_rejection");
    assert_eq!(record["evaluated_path"], "/not-sanctioned/escape.txt");
    assert_eq!(record["resolved_path"], "/not-sanctioned/escape.txt");
    assert_eq!(record["matched_rule"], "none");
    assert_eq!(record["payload_bytes"], expected_payload_bytes);
}
